//! What an app did to files, compared like the calls it sends.

use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::log::{Kind, Statement};
use crate::values;

/// Longer texts are only compared as a whole.
const LONGEST_TEXT: usize = 100_000;

/// Written by tools, not by the code of the app.
const FOLDERS: [&str; 5] = [".cache", ".git", ".next", "__pycache__", "node_modules"];
/// Logs have the time in every line, and databases are compared by their queries.
const ENDINGS: [&str; 8] = [
    "db",
    "db-journal",
    "db-wal",
    "lock",
    "log",
    "pid",
    "sqlite",
    "sqlite3",
];

/// `notes` are the ones that `hold.js` and `hold.py` wrote during one request. `folder` is where the
/// app runs.
pub fn statements(notes: &str, folder: &Path) -> Vec<Statement> {
    let (mut written, mut removed) = (BTreeSet::new(), BTreeSet::new());
    for note in notes.lines() {
        let mut parts = note.splitn(3, '\t');
        let (what, path) = (parts.next(), parts.nth(1).map(PathBuf::from));
        match (what, path) {
            (Some("wrote"), Some(path)) => drop(written.insert(path)),
            // One that was only there for a moment doesn't count.
            (Some("removed"), Some(path)) if !written.remove(&path) => drop(removed.insert(path)),
            _ => {}
        }
    }
    let removed = removed.into_iter().filter(|path| !path.exists());
    let removed = removed.map(|path| ("delete", path, Value::Null));
    let written = written.into_iter().filter_map(|path| {
        let bytes = fs::read(&path).ok()?;
        Some(("write", path, content(bytes)))
    });
    written
        .chain(removed)
        .filter_map(|(what, path, content)| {
            let mut sent = json!({ "name": path.file_name()?.to_string_lossy() });
            if !content.is_null() {
                sent["content"] = content;
            }
            Some(Statement {
                sql: format!("{what} {}", place(&path, folder)?),
                parameters: vec![sent.to_string()],
                kind: Kind::Passed,
            })
        })
        .collect()
}

fn content(bytes: Vec<u8>) -> Value {
    match String::from_utf8(bytes) {
        Ok(text) if text.len() <= LONGEST_TEXT => {
            serde_json::from_str(&text).unwrap_or_else(|_| text.lines().collect())
        }
        other => {
            let bytes = other.map_or_else(|error| error.into_bytes(), String::into_bytes);
            let mut hash = DefaultHasher::new();
            bytes.hash(&mut hash);
            json!(format!(
                "{} bytes, {:08x}",
                bytes.len(),
                hash.finish() as u32
            ))
        }
    }
}

/// Such as `uploads/*.png`, since the name is often a new one every time. `None` for files that
/// don't matter.
fn place(path: &Path, folder: &Path) -> Option<String> {
    let ending = path.extension().unwrap_or_default().to_string_lossy();
    let inside = path.strip_prefix(folder);
    let is_temporary = inside.is_err() && path.starts_with(env::temp_dir());
    let parts: Vec<_> = inside
        .unwrap_or(path)
        .parent()?
        .iter()
        .map(|part| part.to_string_lossy())
        .collect();
    let is_by_tool = parts.iter().any(|part| FOLDERS.contains(&&**part));
    if is_temporary || is_by_tool || ENDINGS.contains(&&*ending) {
        return None;
    }
    let mut place = String::new();
    for part in parts {
        let is_number = part.bytes().all(|byte| byte.is_ascii_digit());
        place += &if is_number {
            "*".into()
        } else {
            values::masked(&part)
        };
        place += "/";
    }
    Some(match ending.is_empty() {
        true => format!("{place}*"),
        false => format!("{place}*.{ending}"),
    })
}
