//! Problems that show in a run by themselves, so they can be older than the edit.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::LazyLock;

use anyhow::Result;
use regex::Regex;
use serde_json::Value;

use crate::compare::cut_at;
use crate::log::{Kind, Moment};
use crate::run::Run;
use crate::settings::Settings;
use crate::status;

/// A page that needs a few related things can load them one by one. More than that is mostly a query
/// for each row.
const LEAST_REPEATED: usize = 5;
const MOST_REQUESTS: usize = 5;
const LONGEST_STATEMENT: usize = 160;

/// How bcrypt, Argon2, scrypt and PBKDF2 are written by the usual libraries.
static HASH: LazyLock<Regex> = LazyLock::new(|| {
    let start = r"^(\{\w+\})?(\$2[abxy]?\$\d\d\$|\$argon2|\$?scrypt[:$]|\$?pbkdf2[-_:])";
    Regex::new(start).unwrap()
});

#[derive(Clone)]
pub struct Note {
    request: String,
    /// Such as `A password hash in the answer, at user.password`.
    what: String,
    /// The same for the same problem, whatever the ids and counts are.
    key: String,
    /// The old version has it too.
    is_old: bool,
}

pub fn find(settings: &Settings, old: &Run, new: &Run) -> Vec<Note> {
    let old: BTreeSet<_> = in_run(settings, old)
        .into_iter()
        .map(|note| note.key)
        .collect();
    let mut seen = BTreeSet::new();
    let notes = in_run(settings, new).into_iter();
    let notes = notes.filter(|note| seen.insert(note.key.clone()));
    notes
        .map(|note| Note {
            is_old: old.contains(&note.key),
            ..note
        })
        .collect()
}

fn in_run(settings: &Settings, run: &Run) -> Vec<Note> {
    let columns = Regex::new("(?i)^select .*? from ").unwrap();
    let mut notes = Vec::new();
    for (index, (request, answer)) in settings.sent().zip(&run.answers).enumerate() {
        let route = request.send.split('?').next().unwrap_or_default();
        let mut add = |what: String, about: &str| {
            notes.push(Note {
                request: request.label(),
                what,
                key: format!("{route} {about}"),
                is_old: false,
            });
        };
        if !answer.is_failed()
            && let Ok(body) = serde_json::from_str(&answer.body)
        {
            let mut found = BTreeMap::new();
            find_passwords(&body, "", &mut found);
            for (place, kind) in found {
                add(format!("{kind} in the answer, at {place}"), &place);
            }
        }
        let transactions = run.transactions.iter();
        let transactions = transactions.filter(|done| done.moment == Moment::Request(index));
        let mut times = BTreeMap::<_, usize>::new();
        for statement in transactions.flat_map(|done| &done.statements) {
            if statement.kind == Kind::Query
                && let Some(shape) = statement.shape()
                && shape
                    .get(..6)
                    .is_some_and(|word| word.eq_ignore_ascii_case("select"))
            {
                *times.entry(shape).or_default() += 1;
            }
        }
        for (shape, times) in times {
            if times >= LEAST_REPEATED {
                // The table says more than its columns.
                let table = columns.replace(&shape, "SELECT ... FROM ");
                let query = cut_at(&table, LONGEST_STATEMENT);
                add(
                    format!("The same query {times} times for one request: {query}"),
                    &shape,
                );
            }
        }
    }
    notes
}

/// Puts what kind it is under its place in the JSON, such as `users[].password`.
fn find_passwords(value: &Value, place: &str, found: &mut BTreeMap<String, &'static str>) {
    match value {
        Value::Object(fields) => {
            for (name, value) in fields {
                let place = match place {
                    "" => name.clone(),
                    _ => format!("{place}.{name}"),
                };
                find_passwords(value, &place, found);
            }
        }
        Value::Array(values) => {
            for value in values {
                find_passwords(value, &format!("{place}[]"), found);
            }
        }
        Value::String(text) => {
            let name = place.rsplit('.').next().unwrap_or_default();
            let name = name.to_lowercase().replace(['_', '-'], "");
            // A message about the field isn't one, and neither is `****`.
            let is_word = !text.is_empty() && !text.contains(char::is_whitespace);
            let is_hidden = text.chars().all(|c| "*•".contains(c));
            if HASH.is_match(text) {
                found.insert(place.into(), "A password hash");
            } else if ["password", "passwordhash", "hashedpassword"].contains(&&*name)
                && is_word
                && !is_hidden
            {
                found.insert(place.into(), "A password");
            }
        }
        _ => {}
    }
}

/// The ones that weren't listed for this settings file in the last check. `data` is the project's
/// data folder.
pub fn unknown(notes: &[Note], config: &Path, data: &Path) -> Result<Vec<Note>> {
    let keys: Vec<_> = notes.iter().map(|note| note.key.clone()).collect();
    let known = status::remember(&data.join("notes.json"), config, &keys)?;
    let notes = notes.iter().filter(|note| !known.contains(&note.key));
    Ok(notes.cloned().collect())
}

pub fn text(notes: &[Note]) -> String {
    let mut groups = Vec::<(&Note, Vec<&str>)>::new();
    for note in notes {
        match groups.iter_mut().find(|(first, _)| first.what == note.what) {
            Some((_, requests)) => requests.push(&note.request),
            None => groups.push((note, vec![&note.request])),
        }
    }
    let mut text = String::new();
    for (note, requests) in groups {
        let is_new = if note.is_old {
            ""
        } else {
            " (new with this edit)"
        };
        text += &format!("  {}{is_new}\n", note.what);
        for request in requests.iter().take(MOST_REQUESTS) {
            text += &format!("    {request}\n");
        }
        if requests.len() > MOST_REQUESTS {
            text += &format!("    and {} more requests\n", requests.len() - MOST_REQUESTS);
        }
    }
    text
}
