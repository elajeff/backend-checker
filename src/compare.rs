use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use crate::proxy::Transaction;
use crate::requests::Answer;
use crate::run::{IDLE, READY_CHECK, Run, STARTUP};
use crate::sql;

/// Values that are new on every run: UUIDs, timestamps and signed tokens.
static CHANGES_EVERY_RUN: LazyLock<Regex> = LazyLock::new(|| {
    let uuid = r"[0-9a-fA-F]{8}(-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}";
    let time = r"\d{4}-\d\d-\d\d[T ]\d\d:\d\d(:\d\d(\.\d+)?)?(Z|[+-]\d\d:?\d\d)?";
    let token = r"eyJ[\w-]+\.[\w-]+\.[\w-]+";
    Regex::new(&format!("{uuid}|{time}|{token}")).unwrap()
});

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Answer,
    /// How many more or fewer times the statement was sent.
    Statements(i32),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Difference {
    pub kind: Kind,
    /// The status, field or statement that differs, without positions in lists.
    pub place: String,
    pub text: String,
}

impl Difference {
    fn new(place: &str, text: String) -> Self {
        let names = place
            .split('.')
            .filter(|part| part.parse::<usize>().is_err());
        Self {
            kind: Kind::Answer,
            place: names.collect::<Vec<_>>().join("."),
            text,
        }
    }
}

/// What the request with this index did differently in two runs.
pub fn runs(index: usize, old: &Run, new: &Run, background: &HashSet<String>) -> Vec<Difference> {
    let mut found = answers(&old.answers[index], &new.answers[index]);
    let own = |run: &Run| -> Vec<Vec<String>> {
        run.transactions
            .iter()
            .filter(|transaction| transaction.request == index + 1)
            .map(shapes)
            .filter(|shapes| first(shapes).is_none_or(|shape| !background.contains(shape)))
            .collect()
    };
    found.extend(statements(&own(old), &own(new)));
    found
}

/// First statements of the transactions that run while nothing is asked, or at startup.
pub fn background(runs: &[&Run]) -> HashSet<String> {
    let first_during = |request| -> HashSet<String> {
        runs.iter()
            .flat_map(|run| &run.transactions)
            .filter(|transaction| transaction.request == request)
            .filter_map(|transaction| first(&shapes(transaction)).cloned())
            .collect()
    };
    // The app was asked whether it's ready during startup, and a request can run the same query.
    let startup = &first_during(STARTUP) - &first_during(READY_CHECK);
    &startup | &first_during(IDLE)
}

fn shapes(transaction: &Transaction) -> Vec<String> {
    let statements = transaction.statements.iter();
    statements.filter_map(|sql| sql::shape(sql)).collect()
}

fn first(shapes: &[String]) -> Option<&String> {
    shapes
        .iter()
        .find(|shape| !shape.starts_with("BEGIN") && !shape.starts_with("START TRANSACTION"))
}

fn answers(old: &Answer, new: &Answer) -> Vec<Difference> {
    let mut found = Vec::new();
    if old.status != new.status {
        let text = format!("status {} -> {}", old.status(), new.status());
        found.push(Difference::new("status", text));
    }
    if old.status.is_none() || new.status.is_none() {
        return found;
    }
    // In a fixed order, since equal changes are only grouped if they're listed the same way.
    let parsed = |body: &str| {
        serde_json::from_str(body).map(|mut body: Value| {
            body.sort_all_objects();
            body
        })
    };
    match (parsed(&old.body), parsed(&new.body)) {
        (Ok(old), Ok(new)) => values("", &old, &new, &mut found),
        _ => values(
            "",
            &Value::String(old.body.clone()),
            &Value::String(new.body.clone()),
            &mut found,
        ),
    }
    found
}

/// Statements that were sent more or less often.
fn statements(old: &[Vec<String>], new: &[Vec<String>]) -> Vec<Difference> {
    let mut counts = BTreeMap::<&String, i32>::new();
    for (transactions, step) in [(old, -1), (new, 1)] {
        for shape in transactions.iter().flatten() {
            *counts.entry(shape).or_default() += step;
        }
    }
    let changed = counts.into_iter().filter(|(_, count)| *count != 0);
    changed
        .map(|(shape, count)| Difference {
            kind: Kind::Statements(count),
            place: shape.clone(),
            text: format!("{count:+}x {shape}"),
        })
        .collect()
}

fn values(path: &str, old: &Value, new: &Value, found: &mut Vec<Difference>) {
    let inside = |key: &str| match path {
        "" => key.to_string(),
        _ => format!("{path}.{key}"),
    };
    let name = if path.is_empty() { "answer" } else { path };
    match (old, new) {
        (Value::Object(old), Value::Object(new)) => {
            for (key, value) in old {
                match new.get(key) {
                    Some(other) => values(&inside(key), value, other, found),
                    None => found.push(Difference::new(
                        &inside(key),
                        format!("{} is gone, was {}", inside(key), short(value)),
                    )),
                }
            }
            for (key, value) in new.iter().filter(|(key, _)| !old.contains_key(*key)) {
                let text = format!("{} is new: {}", inside(key), short(value));
                found.push(Difference::new(&inside(key), text));
            }
        }
        // With a different length the items don't line up, so comparing them one by one would
        // report every item after the first missing one.
        (Value::Array(old), Value::Array(new)) if old.len() != new.len() => {
            let text = format!("{name}: {} -> {} items", old.len(), new.len());
            found.push(Difference::new(name, text));
        }
        (Value::Array(old), Value::Array(new)) => {
            for (index, (old, new)) in old.iter().zip(new).enumerate() {
                values(&inside(&index.to_string()), old, new, found);
            }
        }
        _ if masked(old) != masked(new) => {
            let text = format!("{name}: {} -> {}", short(old), short(new));
            found.push(Difference::new(name, text));
        }
        _ => {}
    }
}

fn masked(value: &Value) -> String {
    CHANGES_EVERY_RUN
        .replace_all(&value.to_string(), "*")
        .into_owned()
}

fn short(value: &Value) -> String {
    let text = value.to_string();
    match text.char_indices().nth(80) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(found: Vec<Difference>) -> Vec<String> {
        found
            .into_iter()
            .map(|difference| difference.text)
            .collect()
    }

    fn differences(old: &str, new: &str) -> Vec<String> {
        let answer = |body: &str| Answer {
            status: Some(200),
            body: body.into(),
            not_saved: Vec::new(),
        };
        texts(answers(&answer(old), &answer(new)))
    }

    #[test]
    fn names_the_fields_that_changed() {
        assert_eq!(
            differences(
                r#"{"user":{"name":"Ria","bio":null},"tags":["a","b"],"count":2}"#,
                r#"{"user":{"name":"Ria","password":"$2a"},"tags":["a","c"],"count":6}"#,
            ),
            [
                "count: 2 -> 6",
                r#"tags.1: "b" -> "c""#,
                "user.bio is gone, was null",
                r#"user.password is new: "$2a""#,
            ]
        );
        assert_eq!(differences("[1,2,3]", "[2,3]"), ["answer: 3 -> 2 items"]);
        assert_eq!(
            differences("<p>old</p>", "<p>new</p>"),
            [r#"answer: "<p>old</p>" -> "<p>new</p>""#]
        );
    }

    #[test]
    fn ignores_ids_times_and_tokens() {
        let old = r#"{"id":"7d3f0b1c-1f7e-4c8e-9d43-0c9a5b8f2a11","at":"2026-12-22T10:00:01.123Z","token":"eyJhbGci.eyJzdWIi.c2ln"}"#;
        let new = r#"{"id":"00000000-1f7e-4c8e-9d43-0c9a5b8f2a11","at":"2026-12-22T10:00:02Z","token":"eyJhbGci.eyJzdWIi.b3Ro"}"#;
        assert_eq!(differences(old, new), Vec::<String>::new());
        // A day without a time is data, not a clock reading.
        assert_eq!(
            differences(r#""2020-01-02""#, r#""2020-01-03""#),
            [r#"answer: "2020-01-02" -> "2020-01-03""#]
        );
    }

    fn run(transactions: &[(usize, &[&str])]) -> Run {
        let answer = || Answer {
            status: Some(200),
            body: String::new(),
            not_saved: Vec::new(),
        };
        let transaction = |(request, statements): &(usize, &[&str])| Transaction {
            request: *request,
            statements: statements.iter().map(|sql| sql.to_string()).collect(),
        };
        Run {
            answers: vec![answer(), answer()],
            transactions: transactions.iter().map(transaction).collect(),
            openapi: None,
        }
    }

    #[test]
    fn counts_statements_of_the_same_request() {
        let old = run(&[(1, &["BEGIN", "SELECT 1", "COMMIT"]), (2, &["SELECT 1"])]);
        let new = run(&[(1, &["SELECT 2"]), (1, &["SELECT 3"])]);
        assert_eq!(
            texts(runs(0, &old, &new, &HashSet::new())),
            ["-1x BEGIN", "-1x COMMIT", "+1x SELECT ?"]
        );
    }

    #[test]
    fn leaves_out_background_work_but_not_the_ready_check() {
        let job: &[&str] = &["BEGIN", "SELECT * FROM jobs", "DELETE FROM jobs", "COMMIT"];
        let old = run(&[
            (IDLE, job),
            (READY_CHECK, job),
            (STARTUP, &["SELECT * FROM vets"]),
            (READY_CHECK, &["SELECT * FROM vets"]),
        ]);
        let new = run(&[(1, job), (1, &["SELECT * FROM vets"])]);
        assert_eq!(
            texts(runs(0, &old, &new, &background(&[&old, &new]))),
            ["+1x SELECT * FROM vets"]
        );
    }
}
