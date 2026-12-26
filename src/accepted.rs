//! Changes that are meant to be there, so a check doesn't list them again. Each entry stands for one
//! change of one request, with the values in it.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::checkout::{self, git};
use crate::compare::{Changed, Difference};

const ABOUT: &str = "\
# Changes that are meant to be there. `backend-checker accept` adds them, and a check doesn't list
# them again. If one of them changes further, it's listed. Commit this together with the edit. From
# then on both versions have the entry, and it does nothing anymore.
";

#[derive(Clone, Deserialize, PartialEq, Serialize)]
struct Entry {
    request: String,
    change: String,
    /// A hash of the change with its whole values, since `change` only shows the start of long ones.
    exact: String,
    /// The last commit at that time.
    since: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

#[derive(Default, Deserialize, Serialize)]
struct Entries {
    #[serde(default)]
    accepted: Vec<Entry>,
}

/// What a check doesn't have to list.
#[derive(Default)]
pub struct Accepted(HashSet<(String, String)>);

fn file(config: &Path) -> PathBuf {
    config.with_extension("accepted.toml")
}

fn read(config: &Path) -> Result<Entries> {
    let file = file(config);
    if !file.exists() {
        return Ok(Entries::default());
    }
    let text = fs::read_to_string(&file)?;
    toml::from_str(&text).with_context(|| format!("can't use {}", file.display()))
}

impl Accepted {
    /// The entries for comparing with the commit `old`. If that one has an entry already, it behaves
    /// that way too, and the same change once more is another one.
    pub fn load(config: &Path, old: &str) -> Result<Self> {
        let config = std::path::absolute(config)?;
        let mut entries = read(&config)?.accepted;
        if entries.is_empty() {
            return Ok(Self::default());
        }
        let folder = config.parent().context("the settings file has no folder")?;
        let name = file(&config);
        let name = name.file_name().unwrap_or_default().to_string_lossy();
        let before = git(folder, &["show", &format!("{old}:./{name}")]).unwrap_or_default();
        let before: Entries = toml::from_str(&before).unwrap_or_default();
        entries.retain(|entry| !before.accepted.contains(entry));
        // Without the file in Git, only the commit tells.
        if git(folder, &["check-ignore", "-q", &name]).is_ok() {
            let old = git(folder, &["rev-parse", old])?;
            entries.retain(|entry| {
                let is_older = ["merge-base", "--is-ancestor", &entry.since, &old];
                entry.since == old || git(folder, &is_older).is_err()
            });
        }
        let entries = entries.into_iter();
        Ok(Self(
            entries.map(|entry| (entry.request, entry.exact)).collect(),
        ))
    }

    /// Takes them out of the changes and returns how many there were.
    pub fn take_out(&self, changed: &mut Vec<Changed>) -> usize {
        let mut count = 0;
        for request in changed.iter_mut() {
            let before = request.changes.len();
            let name = &request.request;
            let is_accepted =
                |change: &Difference| self.0.contains(&(name.clone(), change.exact()));
            request.changes.retain(|change| !is_accepted(change));
            count += before - request.changes.len();
        }
        changed.retain(|request| !request.changes.is_empty());
        count
    }
}

/// Keeps what a check found, for `accept`.
pub fn save(config: &Path, project: &Path, changed: &[Changed]) -> Result<()> {
    let changes = changed.iter().flat_map(|request| {
        let changes = request.changes.iter();
        changes.map(|change| json!([request.request, change.text, change.exact()]))
    });
    let name = std::path::absolute(config)?.display().to_string();
    let file = checkout::data_folder(project)?.join("last.json");
    // There can be more than one backend in the repository.
    let text = fs::read_to_string(&file).unwrap_or_default();
    let mut all: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!({}));
    all[name] = changes.collect();
    Ok(fs::write(file, all.to_string())?)
}

/// The requests with changes that were accepted since the last commit, and why.
pub fn since_commit(config: &Path, project: &Path) -> Result<Vec<String>> {
    let head = git(project, &["rev-parse", "HEAD"])?;
    let entries = read(config)?.accepted.into_iter();
    let mut lines: Vec<_> = entries
        .filter(|entry| entry.since == head)
        .map(|Entry { request, note, .. }| match note {
            Some(note) => format!("{request}: {note}"),
            None => request,
        })
        .collect();
    lines.dedup();
    Ok(lines)
}

/// Accepts what the last check found, for these requests or for all of them.
pub fn accept(
    config: &Path,
    project: &Path,
    requests: &[String],
    all: bool,
    note: Option<String>,
) -> Result<()> {
    let name = std::path::absolute(config)?.display().to_string();
    let text = fs::read_to_string(checkout::data_folder(project)?.join("last.json"));
    let last: Value = serde_json::from_str(&text.unwrap_or_default()).unwrap_or_default();
    let last: Vec<[String; 3]> = serde_json::from_value(last[name].clone()).unwrap_or_default();
    if last.is_empty() {
        bail!("the last check found no changes, so there's nothing to accept");
    }
    let mut names: Vec<_> = last.iter().map(|[request, ..]| request.as_str()).collect();
    names.dedup();
    if !all && requests.is_empty() {
        bail!(
            "name the requests whose changes are meant to be there, or use --all. The last check \
             found these:\n  {}",
            names.join("\n  ")
        );
    }
    if let Some(other) = requests.iter().find(|name| !names.contains(&name.as_str())) {
        bail!(
            "the last check found no changes for `{other}`, only for these:\n  {}",
            names.join("\n  ")
        );
    }
    let since = git(project, &["rev-parse", "HEAD"])?;
    let mut entries = read(config)?;
    let mut count = 0;
    for [request, change, exact] in last {
        if !all && !requests.contains(&request) {
            continue;
        }
        let entry = Entry {
            request,
            change,
            exact,
            since: since.clone(),
            note: note.clone(),
        };
        let is_same =
            |other: &&mut Entry| (&other.request, &other.exact) == (&entry.request, &entry.exact);
        match entries.accepted.iter_mut().find(is_same) {
            Some(other) if *other == entry => continue,
            Some(other) => *other = entry,
            None => entries.accepted.push(entry),
        }
        count += 1;
    }
    let file = file(config);
    fs::write(&file, format!("{ABOUT}\n{}", toml::to_string(&entries)?))?;
    let changes = if count == 1 { "change" } else { "changes" };
    println!("Accepted {count} {changes}. They're in {}.", file.display());
    Ok(())
}
