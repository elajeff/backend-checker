use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::checkout::{self, git};
use crate::edits::Edits;
use crate::settings::Settings;
use crate::switch;

/// The files as they were at the last automatic check. `refs/worktree` isn't shared between
/// worktrees and isn't pushed.
const CHECKED: &str = "refs/worktree/backend-checker";

/// Claude Code cuts long hook output, so the whole report goes into a file.
const LONGEST_REPORT: usize = 6000;

/// Runs as a hook when an AI has finished its answer. The tool passes the hook's input on stdin.
/// Returns the exit code.
pub fn run(json: bool) -> Result<u8> {
    let input: Value = serde_json::from_reader(io::stdin()).context("can't read the hook input")?;
    // Only Cursor sends this. It ignores a message after an answer that was stopped.
    if input["status"]
        .as_str()
        .is_some_and(|status| status != "completed")
    {
        return Ok(0);
    }
    let mut messages = Vec::new();
    for folder in folders(&input)? {
        match check(&folder) {
            Ok(message) => messages.extend(message),
            Err(error) => messages.push(format!(
                "backend-checker couldn't check the last edit: {error:#}"
            )),
        }
    }
    if messages.is_empty() {
        return Ok(0);
    }
    let text = messages.join("\n");
    // Cursor also runs the hooks in Claude Code's settings, so the options don't tell who asks.
    if input.get("cursor_version").is_some() {
        println!("{}", json!({ "followup_message": text }));
    } else if json {
        println!("{}", json!({ "decision": "block", "reason": text }));
    } else {
        eprintln!("{text}");
        return Ok(2);
    }
    Ok(0)
}

/// The folders the AI works in. Cursor has a list, and writes `/c:/project` on Windows.
fn folders(input: &Value) -> Result<Vec<PathBuf>> {
    if let Some(folder) = input["cwd"].as_str() {
        return Ok(vec![folder.into()]);
    }
    let roots = input["workspace_roots"]
        .as_array()
        .context("no folder in the hook input")?;
    let roots = roots.iter().filter_map(Value::as_str);
    Ok(roots
        .map(|root| match root.strip_prefix('/') {
            Some(path) if path.get(1..2) == Some(":") => path.into(),
            _ => root.into(),
        })
        .collect())
}

/// Checks what changed since the last automatic check. Returns the text for the AI if the backend
/// does something else now.
fn check(folder: &Path) -> Result<Option<String>> {
    if !switch::is_on(folder) {
        return Ok(None);
    }
    let Ok(head) = git(folder, &["rev-parse", "HEAD"]) else {
        return Ok(None);
    };
    let configs = find_settings(folder)?;
    if configs.is_empty() {
        return Ok(None);
    }

    let _lock = checkout::lock(folder)?;
    let new = checkout::snapshot(folder)?;
    let old = git(folder, &["rev-parse", "--verify", CHECKED]).unwrap_or(head);
    // Also when nothing was edited, or an edit that's committed right away would be compared with
    // itself. And also when the check fails, so the same error isn't repeated after every answer.
    git(folder, &["update-ref", CHECKED, &new])?;
    if git(folder, &["diff", "--name-only", &old, &new])?.is_empty() {
        return Ok(None);
    }

    let mut reports = Vec::new();
    let mut not_saved = Vec::new();
    for config in configs {
        let settings = Settings::load(&config)?;
        let project = settings.folder(&config)?;
        if !settings.app.watch.is_empty() {
            let mut diff = vec!["diff", "--name-only", &old, &new, "--"];
            diff.extend(settings.app.watch.iter().map(String::as_str));
            if git(&project, &diff)?.is_empty() {
                continue;
            }
        }
        let before = checkout::check_out(&project, &old, &settings.app.share, "old")?;
        let after = checkout::check_out(&project, &new, &settings.app.share, "new")?;
        let edits = Edits::between(&project, &old, &new, &settings.app.watch)?;
        let result = crate::compare_versions(&settings, &before, &after, &edits, false)?;
        if result.changed {
            reports.push(result.report);
        }
        not_saved.extend(result.not_saved);
    }
    let not_saved = (!not_saved.is_empty()).then(|| {
        format!(
            "backend-checker couldn't check all of the last edit. {}",
            not_saved.join("\n")
        )
    });
    if reports.is_empty() {
        return Ok(not_saved);
    }
    let report = reports.join("\n");
    let file = checkout::data_folder(folder)?.join("report.txt");
    fs::write(&file, &report)?;
    let messages = [Some(message(&report, &file)), not_saved];
    Ok(Some(
        messages
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("\n"),
    ))
}

fn message(report: &str, file: &Path) -> String {
    let mut end = report.len().min(LONGEST_REPORT);
    while !report.is_char_boundary(end) {
        end -= 1;
    }
    let rest = match end < report.len() {
        true => format!("\n... the rest is in {}\n", file.display()),
        false => String::new(),
    };
    format!(
        "backend-checker ran by itself after the last edit. It sent the same requests to the \
         backend from before and after the edit, and these got another answer or ran other \
         database queries. The user turned this on to hear in a few plain sentences what \
         changed, and above all what they didn't ask for. They decide what to do about it, so \
         nothing needs to be edited now.\n\n{}{rest}",
        &report[..end]
    )
}

/// The settings file of the folder or the closest one above it, or else every one in the
/// repository, for sessions started at the top of it.
fn find_settings(folder: &Path) -> Result<Vec<PathBuf>> {
    let root = PathBuf::from(git(folder, &["rev-parse", "--show-toplevel"])?);
    let above = folder
        .ancestors()
        .map(|folder| folder.join("backend-checker.toml"))
        .find(|file| file.exists());
    if let Some(file) = above {
        return Ok(vec![file]);
    }
    let pattern = ":(glob)**/backend-checker.toml";
    let args = ["ls-files", "-co", "--exclude-standard", pattern];
    let files = git(&root, &args)?;
    Ok(files.lines().map(|file| root.join(file)).collect())
}
