use std::collections::{BTreeMap, HashSet};

use serde_json::Value;

use crate::proxy::Transaction;
use crate::requests::Answer;
use crate::run::{IDLE, READY_CHECK, Run, STARTUP};
use crate::sql;
use crate::values::{self, Values};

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
            place: values::masked(&names.collect::<Vec<_>>().join(".")),
            text,
        }
    }
}

/// What each request did differently in two runs. `fixed` are ids that have to stay the same.
pub fn runs(
    old: &Run,
    new: &Run,
    fixed: &HashSet<String>,
    background: &HashSet<String>,
) -> Vec<Vec<Difference>> {
    let mut values = Values::new(old, new, fixed);
    let own = |run: &Run, index: usize| -> Vec<Vec<String>> {
        run.transactions
            .iter()
            .filter(|transaction| transaction.request == index + 1)
            .map(shapes)
            .filter(|shapes| first(shapes).is_none_or(|shape| !background.contains(shape)))
            .collect()
    };
    let answers = old.answers.iter().zip(&new.answers).enumerate();
    answers
        .map(|(index, (old_answer, new_answer))| {
            let mut found = compare_answers(old_answer, new_answer, &mut values);
            found.extend(statements(&own(old, index), &own(new, index)));
            found
        })
        .collect()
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

fn compare_answers(old: &Answer, new: &Answer, values: &mut Values) -> Vec<Difference> {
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
        (Ok(old), Ok(new)) => compare_json("", &old, &new, values, &mut found),
        _ => compare_json(
            "",
            &Value::String(old.body.clone()),
            &Value::String(new.body.clone()),
            values,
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

fn compare_json(
    path: &str,
    old: &Value,
    new: &Value,
    values: &mut Values,
    found: &mut Vec<Difference>,
) {
    let inside = |key: &str| match path {
        "" => key.to_string(),
        _ => format!("{path}.{key}"),
    };
    let name = if path.is_empty() { "answer" } else { path };
    match (old, new) {
        (Value::Object(old), Value::Object(new)) => {
            for (key, value) in old {
                match new.get(key) {
                    Some(other) => compare_json(&inside(key), value, other, values, found),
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
            let (mut gone, mut added) = unmatched(old, new, values);
            // An item that's in both but has changed is compared like in any other list.
            gone.retain(|(index, old)| {
                let id = old.get("id");
                let same_id = |(_, new): &(usize, &Value)| match (id, new.get("id")) {
                    (Some(old), Some(new)) => values.same(&old.to_string(), &new.to_string()),
                    _ => false,
                };
                let Some(position) = added.iter().position(same_id) else {
                    return true;
                };
                let (_, new) = added.remove(position);
                compare_json(&inside(&index.to_string()), old, new, values, found);
                false
            });
            let mut text = format!("{name}: {} -> {} items", old.len(), new.len());
            for (what, items) in [("gone", gone), ("new", added)] {
                if !items.is_empty() {
                    text += &format!(", {what}: {}", first_items(&items));
                }
            }
            found.push(Difference::new(name, text));
        }
        (Value::Array(old), Value::Array(new)) => {
            for (index, (old, new)) in old.iter().zip(new).enumerate() {
                compare_json(&inside(&index.to_string()), old, new, values, found);
            }
        }
        _ if !values.same(&old.to_string(), &new.to_string()) => {
            let text = format!("{name}: {} -> {}", short(old), short(new));
            found.push(Difference::new(name, text));
        }
        _ => {}
    }
}

type Items<'a> = Vec<(usize, &'a Value)>;

/// The items of both lists that aren't in the other one, going through them in order.
fn unmatched<'a>(
    old: &'a [Value],
    new: &'a [Value],
    values: &mut Values,
) -> (Items<'a>, Items<'a>) {
    let mut gone = Vec::new();
    let mut added: Vec<_> = new.iter().enumerate().collect();
    let mut next = 0;
    for (index, item) in old.iter().enumerate() {
        let same =
            |(_, other): &(usize, &Value)| values.same(&item.to_string(), &other.to_string());
        match added[next..].iter().position(same) {
            Some(skipped) => {
                next += skipped;
                added.remove(next);
            }
            None => gone.push((index, item)),
        }
    }
    (gone, added)
}

fn first_items(items: &Items) -> String {
    const SHOWN: usize = 2;
    let shown: Vec<_> = items
        .iter()
        .take(SHOWN)
        .map(|(_, item)| short(item))
        .collect();
    match items.len() - shown.len() {
        0 => shown.join(", "),
        more => format!("{} and {more} more", shown.join(", ")),
    }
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
        let run = run(&[]);
        let fixed = HashSet::new();
        let mut values = Values::new(&run, &run, &fixed);
        texts(compare_answers(&answer(old), &answer(new), &mut values))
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
        assert_eq!(
            differences("[1,2,3]", "[2,3]"),
            ["answer: 3 -> 2 items, gone: 1"]
        );
        assert_eq!(
            differences("[1,2]", "[2,3,4,5]"),
            ["answer: 2 -> 4 items, gone: 1, new: 3, 4 and 1 more"]
        );
        // The first item changed too.
        assert_eq!(
            differences(r#"[{"id":1,"a":1},{"id":2,"a":1}]"#, r#"[{"id":1,"a":2}]"#),
            [
                "0.a: 1 -> 2",
                r#"answer: 2 -> 1 items, gone: {"a":1,"id":2}"#
            ]
        );
        assert_eq!(
            differences("<p>old</p>", "<p>new</p>"),
            [r#"answer: "<p>old</p>" -> "<p>new</p>""#]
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
            started: 0.0,
            seconds: 0.0,
        }
    }

    fn first_request(old: &Run, new: &Run, background: &HashSet<String>) -> Vec<String> {
        texts(runs(old, new, &HashSet::new(), background).remove(0))
    }

    #[test]
    fn counts_statements_of_the_same_request() {
        let old = run(&[(1, &["BEGIN", "SELECT 1", "COMMIT"]), (2, &["SELECT 1"])]);
        let new = run(&[(1, &["SELECT 2"]), (1, &["SELECT 3"])]);
        assert_eq!(
            first_request(&old, &new, &HashSet::new()),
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
            first_request(&old, &new, &background(&[&old, &new])),
            ["+1x SELECT * FROM vets"]
        );
    }
}
