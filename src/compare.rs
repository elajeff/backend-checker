use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use crate::requests::Answer;

/// Values that are new on every run: UUIDs, timestamps and signed tokens.
static CHANGES_EVERY_RUN: LazyLock<Regex> = LazyLock::new(|| {
    let uuid = r"[0-9a-fA-F]{8}(-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}";
    let time = r"\d{4}-\d\d-\d\d[T ]\d\d:\d\d(:\d\d(\.\d+)?)?(Z|[+-]\d\d:?\d\d)?";
    let token = r"eyJ[\w-]+\.[\w-]+\.[\w-]+";
    Regex::new(&format!("{uuid}|{time}|{token}")).unwrap()
});

/// One line for each difference between two answers to the same request.
pub fn answers(old: &Answer, new: &Answer) -> Vec<String> {
    let mut lines = Vec::new();
    if old.status != new.status {
        lines.push(format!("status {} -> {}", old.status(), new.status()));
    }
    if old.status.is_none() || new.status.is_none() {
        return lines;
    }
    match (
        serde_json::from_str(&old.body),
        serde_json::from_str(&new.body),
    ) {
        (Ok(old), Ok(new)) => values("", &old, &new, &mut lines),
        _ => values(
            "",
            &Value::String(old.body.clone()),
            &Value::String(new.body.clone()),
            &mut lines,
        ),
    }
    lines
}

fn values(path: &str, old: &Value, new: &Value, lines: &mut Vec<String>) {
    let inside = |key: &str| match path {
        "" => key.to_string(),
        _ => format!("{path}.{key}"),
    };
    let name = if path.is_empty() { "answer" } else { path };
    match (old, new) {
        (Value::Object(old), Value::Object(new)) => {
            for (key, value) in old {
                match new.get(key) {
                    Some(other) => values(&inside(key), value, other, lines),
                    None => lines.push(format!("{} is gone, was {}", inside(key), short(value))),
                }
            }
            for (key, value) in new.iter().filter(|(key, _)| !old.contains_key(*key)) {
                lines.push(format!("{} is new: {}", inside(key), short(value)));
            }
        }
        // With a different length the items don't line up, so comparing them one by one would
        // report every item after the first missing one.
        (Value::Array(old), Value::Array(new)) if old.len() != new.len() => {
            lines.push(format!("{name}: {} items -> {}", old.len(), new.len()));
        }
        (Value::Array(old), Value::Array(new)) => {
            for (index, (old, new)) in old.iter().zip(new).enumerate() {
                values(&inside(&index.to_string()), old, new, lines);
            }
        }
        _ if masked(old) != masked(new) => {
            lines.push(format!("{name}: {} -> {}", short(old), short(new)));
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

    fn differences(old: &str, new: &str) -> Vec<String> {
        let answer = |body: &str| Answer {
            status: Some(200),
            body: body.into(),
            not_saved: Vec::new(),
        };
        answers(&answer(old), &answer(new))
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
        assert_eq!(differences("[1,2,3]", "[2,3]"), ["answer: 3 items -> 2"]);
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
}
