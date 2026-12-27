//! What the last check found, for whoever asks later.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf, absolute};

use anyhow::Result;

use crate::accepted;
use crate::check::Comparison;
use crate::checkout;
use crate::settings::Settings;
use crate::switch;

const LAST: &str = "last.txt";

/// Such as `Backend checked: 2 of 23 requests changed.` The AI could leave something out, and this
/// is counted here.
pub fn line<'a>(results: impl Iterator<Item = &'a Comparison> + Clone) -> String {
    let sum = |count: fn(&Comparison) -> usize| -> usize { results.clone().map(count).sum() };
    let sent = sum(|result| result.sent);
    let changed = sum(|result| result.changed.len());
    let slower = sum(|result| result.slower.len());
    let requests = if sent == 1 { "request" } else { "requests" };
    let mut text = match changed {
        0 => format!("Backend checked: {sent} {requests}, nothing changed"),
        _ => format!("Backend checked: {changed} of {sent} {requests} changed"),
    };
    if slower > 0 {
        text += &format!(", {slower} got slower");
    }
    let accepted = sum(|result| result.accepted);
    if accepted > 0 {
        text += &format!(", {accepted} accepted before");
    }
    if sum(|result| result.not_run.len()) > 0 {
        text += ", but not every edit was tried";
    } else if sum(|result| result.not_followed.len()) > 0 {
        text += ", but it can't tell if the edit was tried";
    }
    if sum(|result| result.not_checked.len()) > 0 {
        text += ", but not all of it could be compared";
    }
    text + "."
}

/// Writes down what this check found for a settings file, and returns what the last one did. Other
/// settings files keep theirs.
pub fn remember(file: &Path, config: &Path, found: &[String]) -> Result<Vec<String>> {
    let text = fs::read_to_string(file).unwrap_or_default();
    let mut all: BTreeMap<PathBuf, Vec<String>> = serde_json::from_str(&text).unwrap_or_default();
    let before = all.insert(absolute(config)?, found.to_vec());
    fs::write(file, serde_json::to_string(&all)?)?;
    Ok(before.unwrap_or_default())
}

pub fn save<'a>(
    project: &Path,
    results: impl Iterator<Item = &'a Comparison> + Clone,
) -> Result<()> {
    let mut text = line(results.clone()) + "\n";
    for result in results {
        if result.is_different() {
            text += &format!("\n{}", result.report(false));
        }
    }
    Ok(fs::write(checkout::data_folder(project)?.join(LAST), text)?)
}

/// `plugin` says that the AI tool that asks has the plugin.
pub fn show(config: &Path, plugin: bool) -> Result<()> {
    let settings = Settings::load(config)?;
    let count = settings.sent().count();
    let project = settings.folder(config)?;
    println!("Requests in {}: {count}", config.display());
    println!("{}", switch::text(&project, plugin)?);
    let file = checkout::data_folder(&project)?.join(LAST);
    let Ok(text) = fs::read_to_string(&file) else {
        println!("Nothing has been checked here yet.");
        return Ok(());
    };
    let minutes = fs::metadata(&file)?
        .modified()?
        .elapsed()
        .unwrap_or_default()
        .as_secs()
        / 60;
    let ago = match minutes {
        0 => "less than a minute".to_string(),
        1..60 => format!("{minutes} min"),
        60..1440 => format!("{} h", minutes / 60),
        _ => format!("{} days", minutes / 1440),
    };
    print!("\nLast check, {ago} ago:\n\n{text}");
    let accepted = accepted::since_commit(config, &project)?;
    if !accepted.is_empty() {
        println!("\nYou accepted changes of these requests:");
        for line in accepted {
            println!("  {line}");
        }
    }
    Ok(())
}
