use std::collections::BTreeSet;

use crate::check::Failed;
use crate::compare::{Because, Changed, Difference, Kind, Slower, cut_at};

const MOST_ENTRIES: usize = 10;
/// These get one line each.
const MOST_OTHERS: usize = 10;
const MOST_LINES: usize = 6;
const MOST_REQUESTS: usize = 5;
const MOST_EDITS: usize = 3;
const LONGEST_STATEMENT: usize = 160;

/// Requests that changed in the same way, printed once.
struct Entry<'a> {
    lines: Lines,
    rank: usize,
    requests: Vec<&'a str>,
    because: Option<&'a Because>,
}

struct Lines {
    /// The changes without values, so requests that only differ in those go together.
    what: Vec<String>,
    texts: Vec<String>,
}

/// Puts changed answers first, then writes, locks and transactions, then extra reads.
///
/// Without `full`, a change that many requests have in common is printed with the values of the
/// first one, and what doesn't fit is counted.
pub fn text(changed: &[Changed], sent: usize, full: bool) -> String {
    let mut entries = Vec::<Entry>::new();
    // Without the id or token they need, they fail whatever the edit does to them.
    let (cut_off, others): (Vec<_>, Vec<_>) = changed
        .iter()
        .partition(|changed| !full && !changed.missing.is_empty());
    for Changed {
        request,
        changes,
        because,
        ..
    } in others
    {
        let lines = match full {
            true => all_lines(changes),
            false => short_lines(changes),
        };
        let mut entries_so_far = entries.iter_mut();
        let because = because.as_ref();
        let is_same =
            |entry: &&mut Entry| entry.lines.what == lines.what && entry.because == because;
        match entries_so_far.find(is_same) {
            Some(entry) => entry.requests.push(request),
            None => entries.push(Entry {
                lines,
                rank: rank(changes),
                requests: vec![request],
                because,
            }),
        }
    }
    entries.sort_by_key(|entry| entry.rank);

    let shown = if full { entries.len() } else { MOST_ENTRIES };
    let mut text = String::new();
    for entry in entries.iter().take(shown) {
        for name in names(&entry.requests, full) {
            text += &format!("{name}\n");
        }
        for line in &entry.lines.texts {
            text += &format!("  {line}\n");
        }
        if let Some(because) = entry.because {
            text += &format!("  {}\n", cause(because, full));
        }
        text += "\n";
    }
    if entries.len() > shown {
        text += "Other changes:\n";
        for entry in entries.iter().skip(shown).take(MOST_OTHERS) {
            text += &format!("  {}: {}\n", entry.requests[0], entry.lines.texts[0]);
        }
        let more = entries.iter().skip(shown + MOST_OTHERS);
        let more: usize = more.map(|entry| entry.requests.len()).sum();
        if more > 0 {
            text += &format!("  and in {more} more requests\n");
        }
        text += "\n";
    }
    if !cut_off.is_empty() {
        let missing: BTreeSet<_> = cut_off
            .iter()
            .flat_map(|changed| &changed.missing)
            .collect();
        let missing: Vec<_> = missing.into_iter().map(String::as_str).collect();
        text += &format!(
            "The new answers don't have {}, so these couldn't be compared:\n",
            missing.join(", ")
        );
        let requests: Vec<_> = cut_off
            .iter()
            .map(|changed| changed.request.as_str())
            .collect();
        for name in names(&requests, false) {
            text += &format!("  {name}\n");
        }
        text += "\n";
    }
    let requests = changed.iter().filter(|changed| changed.index < sent);
    text + &format!("{} of {sent} requests changed\n", requests.count())
}

/// The ones that got slower the most, or an empty text.
pub fn slower(requests: &[Slower]) -> String {
    let mut requests: Vec<_> = requests.iter().collect();
    requests.sort_by_key(|slower| slower.old.saturating_sub(slower.new));
    let mut lines = Vec::new();
    for Slower { request, old, new } in requests.iter().take(MOST_REQUESTS) {
        let (old, new) = (old.as_millis(), new.as_millis());
        lines.push(format!("  {request}: {old} ms -> {new} ms\n"));
    }
    if requests.len() > MOST_REQUESTS {
        lines.push(format!("  and {} more\n", requests.len() - MOST_REQUESTS));
    }
    match lines.is_empty() {
        true => String::new(),
        false => format!("\nSlower than before:\n{}", lines.concat()),
    }
}

/// Requests that fail in both versions, or an empty text.
pub fn already_failed(requests: &[Failed], full: bool) -> String {
    if requests.is_empty() {
        return String::new();
    }
    let shown = if full { requests.len() } else { MOST_OTHERS };
    let mut text = "\nThese already failed before the edit:\n".to_string();
    for Failed { request, answer } in requests.iter().take(shown) {
        text += format!("  {request} {answer}").trim_end();
        text += "\n";
    }
    if requests.len() > shown {
        text += &format!("  and {} more, --full lists them\n", requests.len() - shown);
    }
    text + "If one is meant to fail, add the status to it, such as `status = 404`.\n"
}

/// Calls that were held back, or an empty text.
pub fn held(calls: &[String], full: bool) -> String {
    if calls.is_empty() {
        return String::new();
    }
    let shown = if full { calls.len() } else { MOST_OTHERS };
    let mut text = "\nThese calls to other services were held back:\n".to_string();
    for call in calls.iter().take(shown) {
        text += &format!("  {call}\n");
    }
    if calls.len() > shown {
        text += &format!("  and {} more, --full lists them\n", calls.len() - shown);
    }
    text + "Each got an empty answer, as if it had worked. If the app needs a real one, add the host to \
     `save_answers` to ask once and keep the answer, or to `let_through` to ask every time.\n"
}

/// Whether the short text leaves something out.
pub fn is_shortened(changed: &[Changed]) -> bool {
    text(changed, 0, false) != text(changed, 0, true)
}

pub fn with_times(name: &str, times: usize) -> String {
    match times {
        1 => name.to_string(),
        _ => format!("{name} ({times} times)"),
    }
}

fn names(requests: &[&str], full: bool) -> Vec<String> {
    // The same request can be in the list more than once because of `repeat`.
    let mut names = Vec::<(&str, usize)>::new();
    for request in requests {
        match names.iter_mut().find(|(name, _)| name == request) {
            Some((_, times)) => *times += 1,
            None => names.push((request, 1)),
        }
    }
    if !full && names.len() > MOST_REQUESTS {
        // Other endpoints and users say more than the same one with another query.
        let mut endpoints = Vec::new();
        names.retain(|(name, _)| {
            let (send, user) = name.split_once(" as ").unwrap_or((name, ""));
            let endpoint = (send.split('?').next(), user);
            let is_new = endpoints.len() < MOST_REQUESTS && !endpoints.contains(&endpoint);
            if is_new {
                endpoints.push(endpoint);
            }
            is_new
        });
    }
    let left_out = requests.len() - names.iter().map(|(_, times)| times).sum::<usize>();
    let mut names: Vec<_> = names
        .into_iter()
        .map(|(name, times)| with_times(name, times))
        .collect();
    if left_out > 0 {
        let requests = if left_out == 1 { "request" } else { "requests" };
        names.push(format!("and {left_out} more {requests}"));
    }
    names
}

fn all_lines(changes: &[Difference]) -> Lines {
    let texts: Vec<_> = changes.iter().map(|change| change.text.clone()).collect();
    Lines {
        what: texts.clone(),
        texts,
    }
}

fn short_lines(changes: &[Difference]) -> Lines {
    let of = |kinds: fn(&Kind) -> bool| changes.iter().filter(move |change| kinds(&change.kind));
    let mut statements: Vec<_> =
        of(|kind| matches!(kind, Kind::Statements(_) | Kind::Value { .. })).collect();
    let answer = changes.len() - statements.len();
    if answer == 0 {
        return fitting(statement_lines(&statements), statements.len());
    }

    let mut shown: Vec<_> = of(|kind| *kind == Kind::Status).collect();
    if shown.is_empty() {
        shown.extend(of(|kind| matches!(kind, Kind::Answer | Kind::Order)));
        shown.extend(of(|kind| *kind == Kind::Header));
    } else {
        // It's another kind of answer, so what the old one had says little.
        let is_gone = |change: &&Difference| change.what.ends_with(" is gone");
        shown.extend(of(|kind| *kind == Kind::Answer).filter(|change| !is_gone(change)));
    }
    let shown = shown
        .iter()
        .map(|change| (change.what.clone(), change.text.clone()));
    let mut lines = fitting(shown.collect(), answer);
    // A payment or an email matters more than how the app got its data.
    let calls = statements.extract_if(.., |change| change.is_call);
    let calls: Vec<_> = calls.collect();
    let calls = fitting(statement_lines(&calls), calls.len());
    lines.what.extend(calls.what);
    lines.texts.extend(calls.texts);
    let statements = count(statements.len(), "statement changed", "statements changed");
    lines.texts.extend(statements);
    lines
}

/// `lines` are what's changed and the text to print, out of `total` changes.
fn fitting(mut lines: Vec<(String, String)>, total: usize) -> Lines {
    let mut what: Vec<String> = Vec::new();
    // The same field of several items.
    let mut is_new = |line: &(String, String)| {
        let is_new = !what.contains(&line.0);
        if is_new {
            what.push(line.0.clone());
        }
        is_new
    };
    let first: Vec<_> = lines.iter().filter(|line| is_new(line)).cloned().collect();
    if lines.len() > MOST_LINES {
        lines = first;
        lines.truncate(MOST_LINES);
    }
    what.truncate(MOST_LINES);
    let more = count(total - lines.len(), "more change", "more changes");
    let texts = lines.into_iter().map(|(_, text)| text);
    Lines {
        what,
        texts: texts.chain(more).collect(),
    }
}

fn cause(because: &Because, full: bool) -> String {
    if because.edits.is_empty() {
        return "cause not found".into();
    }
    let shown = if full { usize::MAX } else { MOST_EDITS };
    let mut edits: Vec<_> = because.edits.iter().map(String::as_str).collect();
    let more = count(edits.len().saturating_sub(shown), "more", "more");
    edits.truncate(shown);
    edits.extend(more.as_deref());
    format!(
        "{}because of {}{}",
        if because.is_partly { "partly " } else { "" },
        if because.is_wide {
            "one or more of "
        } else {
            ""
        },
        edits.join(", ")
    )
}

fn count(changes: usize, one: &str, more: &str) -> Option<String> {
    match changes {
        0 => None,
        1 => Some(format!("1 {one}")),
        _ => Some(format!("{changes} {more}")),
    }
}

fn statement_lines(statements: &[&Difference]) -> Vec<(String, String)> {
    let line = |change: &&Difference| match &change.kind {
        Kind::Statements(count) => {
            // An edited query is a new statement in place of an old one.
            let rewritten = statements.iter().find_map(|other| match other.kind {
                Kind::Statements(other_count) if (other_count > 0) != (*count > 0) => {
                    differing_part(&change.place, &other.place)
                }
                _ => None,
            });
            let sql = rewritten.unwrap_or_else(|| without_columns(&change.place));
            let sign = if *count > 0 { "+" } else { "-" };
            (format!("{sign} {sql}"), format!("{count:+}x {sql}"))
        }
        Kind::Value {
            change: values,
            statement,
        } => (
            change.what.clone(),
            format!("{values} in {}", without_columns(statement)),
        ),
        _ => (change.what.clone(), change.text.clone()),
    };
    // A new id shows up in every statement that uses it.
    let mut seen = BTreeSet::new();
    let mut shown = statements.to_vec();
    shown.retain(|change| match &change.kind {
        Kind::Value { change, .. } => {
            let values = change.split_once(": ").map(|(_, values)| values);
            seen.insert(values.unwrap_or(change))
        }
        _ => true,
    });
    shown.iter().map(line).collect()
}

/// What `other` doesn't have, with some words around it. None if they have little in common.
fn differing_part(sql: &str, other: &str) -> Option<String> {
    const AROUND: usize = 30;
    let sql: Vec<_> = sql.chars().collect();
    let other: Vec<_> = other.chars().collect();
    let same = |(a, b): &(&char, &char)| a == b;
    let start = sql.iter().zip(&other).take_while(same).count();
    let (rest, other_rest) = (sql[start..].iter().rev(), other[start..].iter().rev());
    let end = rest.zip(other_rest).take_while(same).count();
    if (start + end) * 2 < sql.len().max(other.len()) {
        return None;
    }
    let mut from = start.saturating_sub(AROUND);
    while from > 0 && sql[from - 1] != ' ' {
        from -= 1;
    }
    let mut to = (sql.len() - end + AROUND).min(sql.len());
    while to < sql.len() && sql[to] != ' ' {
        to += 1;
    }
    let part: String = sql[from..to].iter().collect();
    let (before, after) = (
        if from > 0 { "... " } else { "" },
        if to < sql.len() { " ..." } else { "" },
    );
    Some(cut_at(&format!("{before}{part}{after}"), LONGEST_STATEMENT))
}

fn without_columns(statement: &str) -> String {
    const LONG: usize = 40;
    let upper = statement.to_ascii_uppercase();
    let short = match upper.find(" FROM ") {
        Some(from) if upper.starts_with("SELECT ") && from > LONG => {
            format!("SELECT ...{}", &statement[from..])
        }
        _ => statement.into(),
    };
    cut_at(&short, LONGEST_STATEMENT)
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
            Kind::Status | Kind::Answer | Kind::Header | Kind::Order => return 0,
            Kind::Statements(count) => more += count,
            Kind::Value { .. } => more += 1,
        }
    }
    let is_first = |change: &Difference| change.is_call || writes(&change.place);
    if changes.iter().any(is_first) {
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

    fn change(kind: Kind, what: &str, text: &str) -> Difference {
        let place = what.trim_start_matches(['+', '-', ' ']).into();
        Difference {
            kind,
            place,
            what: what.into(),
            text: text.into(),
            whole: String::new(),
            at: None,
            is_call: false,
        }
    }

    fn query(count: i32, sql: &str) -> Difference {
        let sign = if count > 0 { "+" } else { "-" };
        change(
            Kind::Statements(count),
            &format!("{sign} {sql}"),
            &format!("{count:+}x {sql}"),
        )
    }

    fn status(text: &str) -> Difference {
        change(Kind::Status, text, text)
    }

    fn changed(request: &str, changes: &[Difference]) -> Changed {
        Changed {
            index: 0,
            request: request.into(),
            changes: changes.to_vec(),
            missing: Vec::new(),
            because: None,
            is_unsure: false,
        }
    }

    #[test]
    fn puts_answers_first_then_writes_then_reads() {
        let changed = [
            changed("GET /a", &[query(1, "SELECT a, b"), query(-1, "INSERT")]),
            changed("GET /b", &[query(3, "SELECT c")]),
            changed("GET /b", &[query(3, "SELECT c")]),
            changed("GET /c", &[query(2, "SELECT c")]),
            changed("DELETE /d", &[status("status 404 -> 200")]),
        ];
        assert_eq!(
            text(&changed, 9, false),
            "\
DELETE /d
  status 404 -> 200

GET /a
  +1x SELECT a, b
  -1x INSERT

GET /b (2 times)
GET /c
  +3x SELECT c

5 of 9 requests changed
"
        );
    }

    #[test]
    fn prints_similar_changes_once() {
        let total = |values: &str| change(Kind::Answer, "total", &format!("total: {values}"));
        let changed = [
            changed("GET /notes?page=1 as ria", &[total("3 -> 2")]),
            changed("GET /notes?page=2 as ria", &[total("9 -> 8")]),
            changed("GET /notes?page=3 as ria", &[total("9 -> 8")]),
            changed("GET /notes?page=1 as ola", &[total("5 -> 4")]),
            changed("GET /notes?page=2 as ola", &[total("5 -> 4")]),
            changed("GET /notes?page=3 as ola", &[total("5 -> 4")]),
        ];
        assert_eq!(
            text(&changed, 6, false),
            "\
GET /notes?page=1 as ria
GET /notes?page=1 as ola
and 4 more requests
  total: 3 -> 2

6 of 6 requests changed
"
        );
        assert_eq!(text(&changed, 6, true).matches("total: ").count(), 3);
    }

    #[test]
    fn shows_what_a_failed_answer_says_and_what_only_failed_after_it() {
        let failed = [
            status("status 201 -> 500"),
            change(
                Kind::Header,
                "header location is gone",
                "header location is gone",
            ),
            change(Kind::Answer, "id is gone", "id is gone, was 7"),
            change(Kind::Answer, "error is new", "error is new: \"No title\""),
            query(-1, "INSERT"),
        ];
        let mut after = changed("GET /notes/{note}", &[status("status 200 -> 400")]);
        after.missing = vec!["note".into()];
        let changed = [changed("POST /notes", &failed), after];
        assert_eq!(
            text(&changed, 2, false),
            "\
POST /notes
  status 201 -> 500
  error is new: \"No title\"
  2 more changes
  1 statement changed

The new answers don't have note, so these couldn't be compared:
  GET /notes/{note}

2 of 2 requests changed
"
        );
    }

    #[test]
    fn names_calls_next_to_a_changed_answer() {
        let call = Difference {
            is_call: true,
            ..query(-1, "POST https://pay.example/payments")
        };
        let answer = status("status 201 -> 200");
        assert_eq!(
            short_lines(&[answer, call, query(-1, "INSERT")]).texts,
            [
                "status 201 -> 200",
                "-1x POST https://pay.example/payments",
                "1 statement changed"
            ]
        );
    }

    #[test]
    fn shortens_statements() {
        let lines = |changes: &[Difference]| short_lines(changes).texts;
        let columns = "note.id, note.title, note.body, note.owner_id";
        let select = format!("SELECT {columns} FROM note WHERE note.owner_id = ? ORDER BY note.id");
        assert_eq!(
            lines(&[query(2, &select)]),
            ["+2x SELECT ... FROM note WHERE note.owner_id = ? ORDER BY note.id"]
        );
        assert_eq!(
            lines(&[query(-1, &select), query(1, &format!("{select} LIMIT ?"))]),
            [
                "-1x ... note.owner_id = ? ORDER BY note.id",
                "+1x ... note.owner_id = ? ORDER BY note.id LIMIT ?"
            ]
        );
    }
}
