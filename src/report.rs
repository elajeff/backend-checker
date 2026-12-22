use crate::compare::{Difference, Kind};

/// A request and what it did differently.
pub type Changed = (String, Vec<Difference>);

/// Changes that several requests have in common, printed once.
struct Entry {
    changes: Vec<Difference>,
    requests: Vec<String>,
}

/// Puts changed answers first, then writes, locks and transactions, then extra reads.
///
/// Without `full_sql`, long column lists are cut, and next to a changed answer the statements are
/// only counted.
pub fn text(changed: Vec<Changed>, sent: usize, full_sql: bool) -> String {
    let total = changed.len();
    let mut entries = Vec::<Entry>::new();
    for (request, changes) in changed {
        match entries.iter_mut().find(|entry| entry.changes == changes) {
            Some(entry) => entry.requests.push(request),
            None => entries.push(Entry {
                changes,
                requests: vec![request],
            }),
        }
    }
    entries.sort_by_key(|entry| rank(&entry.changes));

    let mut text = String::new();
    for entry in entries {
        // The same request can be in the list more than once because of `repeat`.
        let mut requests = Vec::<(String, usize)>::new();
        for request in entry.requests {
            match requests.iter_mut().find(|(name, _)| *name == request) {
                Some((_, times)) => *times += 1,
                None => requests.push((request, 1)),
            }
        }
        for (request, times) in requests {
            text += &request;
            if times > 1 {
                text += &format!(" ({times} times)");
            }
            text += "\n";
        }
        for line in lines(&entry.changes, full_sql) {
            text += &format!("  {line}\n");
        }
        text += "\n";
    }
    text + &format!("{total} of {sent} requests changed\n")
}

fn lines(changes: &[Difference], full_sql: bool) -> Vec<String> {
    if full_sql {
        return changes.iter().map(|change| change.text.clone()).collect();
    }
    let (answers, statements): (Vec<_>, Vec<_>) = changes
        .iter()
        .partition(|change| matches!(change.kind, Kind::Answer | Kind::Header | Kind::Order));
    if !answers.is_empty() {
        let mut lines: Vec<_> = answers.iter().map(|change| change.text.clone()).collect();
        match statements.len() {
            0 => {}
            1 => lines.push("1 statement changed".into()),
            count => lines.push(format!("{count} statements changed")),
        }
        return lines;
    }
    let short: Vec<_> = statements
        .iter()
        .map(|change| without_columns(&change.place))
        .collect();
    statements
        .iter()
        .zip(&short)
        .map(|(change, text)| {
            // Two statements can differ only in their columns.
            let same = short.iter().filter(|other| *other == text).count();
            match &change.kind {
                Kind::Statements(count) if same == 1 => format!("{count:+}x {text}"),
                Kind::Value { change, statement } => {
                    format!("{change} in {}", without_columns(statement))
                }
                _ => change.text.clone(),
            }
        })
        .collect()
}

fn without_columns(statement: &str) -> String {
    const LONG: usize = 40;
    let upper = statement.to_ascii_uppercase();
    match upper.find(" FROM ") {
        Some(from) if upper.starts_with("SELECT ") && from > LONG => {
            format!("SELECT ...{}", &statement[from..])
        }
        _ => statement.into(),
    }
}

fn rank(changes: &[Difference]) -> usize {
    const WRITES: [&str; 7] = [
        "BEGIN", "COMMIT", "ROLLBACK", "INSERT", "UPDATE", "DELETE", "MERGE",
    ];
    let writes = |statement: &str| {
        statement
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .any(|word| WRITES.contains(&word.to_uppercase().as_str()))
    };
    let mut more = 0;
    for change in changes {
        match change.kind {
            Kind::Answer | Kind::Header | Kind::Order => return 0,
            Kind::Statements(count) => more += count,
            Kind::Value { .. } => more += 1,
        }
    }
    if changes.iter().any(|change| writes(&change.place)) {
        1
    } else if more > 0 {
        2
    } else {
        3
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_equal_changes_and_puts_answers_first() {
        let change = |kind, text: &str| Difference {
            kind,
            place: text.split_once("x ").map_or(text, |(_, sql)| sql).into(),
            text: text.into(),
        };
        let rewritten = vec![
            change(Kind::Statements(1), "+1x SELECT a, b"),
            change(Kind::Statements(-1), "-1x SELECT *"),
        ];
        let more = vec![change(Kind::Statements(3), "+3x SELECT c")];
        let lock = vec![change(Kind::Statements(-1), "-1x SELECT a FOR UPDATE")];
        let status = vec![change(Kind::Answer, "status 404 -> 200")];
        let changed = vec![
            ("GET /a".to_string(), rewritten),
            ("GET /b".to_string(), more.clone()),
            ("GET /b".to_string(), more.clone()),
            ("GET /c".to_string(), more),
            ("PUT /e".to_string(), lock),
            ("DELETE /d".to_string(), status),
        ];
        assert_eq!(
            text(changed, 9, false),
            "\
DELETE /d
  status 404 -> 200

PUT /e
  -1x SELECT a FOR UPDATE

GET /b (2 times)
GET /c
  +3x SELECT c

GET /a
  +1x SELECT a, b
  -1x SELECT *

6 of 9 requests changed
"
        );
    }

    #[test]
    fn shortens_statements() {
        let columns = "note.id, note.title, note.body, note.owner_id";
        let query = |count, columns: &str, table: &str| Difference {
            kind: Kind::Statements(count),
            place: format!("SELECT {columns} FROM {table}"),
            text: format!("{count:+}x SELECT {columns} FROM {table}"),
        };
        let more = [query(2, columns, "note")];
        assert_eq!(lines(&more, false), ["+2x SELECT ... FROM note"]);
        let other_columns = [
            query(-1, columns, "note"),
            query(1, &format!("{columns}, note.pin"), "note"),
        ];
        assert_eq!(lines(&other_columns, false), lines(&other_columns, true));

        let status = Difference {
            kind: Kind::Answer,
            place: "status".into(),
            text: "status 404 -> 200".into(),
        };
        let [first, second] = other_columns;
        assert_eq!(
            lines(&[status, first, second], false),
            ["status 404 -> 200", "2 statements changed"]
        );
    }
}
