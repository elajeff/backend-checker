use crate::compare::{Difference, Kind};

/// Changes that several requests have in common, printed once.
struct Entry {
    changes: Vec<Difference>,
    requests: Vec<String>,
}

/// Puts changed answers first, then writes, locks and transactions, then extra reads.
pub fn text(changed: Vec<(String, Vec<Difference>)>, sent: usize) -> String {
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
        for change in entry.changes {
            text += &format!("  {}\n", change.text);
        }
        text += "\n";
    }
    text + &format!("{total} of {sent} requests changed\n")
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
            Kind::Answer => return 0,
            Kind::Statements(count) => more += count,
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
            place: text.into(),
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
            text(changed, 9),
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
}
