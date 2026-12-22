use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::Value;

use crate::checkout::{self, git};
use crate::settings::Settings;
use crate::switch;

/// The files as they were at the last automatic check. `refs/worktree` isn't shared between
/// worktrees and isn't pushed.
const CHECKED: &str = "refs/worktree/backend-checker";

/// Claude Code cuts long hook output, so the whole report goes into a file.
const LONGEST_REPORT: usize = 6000;

/// Checks what changed since the last automatic check. The AI tool passes its hook input on
/// stdin. Returns the text for the AI if the backend does something else now.
pub fn run() -> Result<Option<String>> {
    let input: Value = serde_json::from_reader(io::stdin()).context("can't read the hook input")?;
    let folder = PathBuf::from(input["cwd"].as_str().context("no cwd in the hook input")?);
    if !switch::is_on(&folder) {
        return Ok(None);
    }
    let Ok(head) = git(&folder, &["rev-parse", "HEAD"]) else {
        return Ok(None);
    };
    let configs = find_settings(&folder)?;
    if configs.is_empty() {
        return Ok(None);
    }

    let _lock = checkout::lock(&folder)?;
    let new = checkout::snapshot(&folder)?;
    let old = git(&folder, &["rev-parse", "--verify", CHECKED]).unwrap_or(head);
    if git(&folder, &["diff", "--name-only", &old, &new])?.is_empty() {
        return Ok(None);
    }
    // Also when the check fails, so the same error isn't repeated after every answer.
    git(&folder, &["update-ref", CHECKED, &new])?;

    let mut reports = Vec::new();
    for config in configs {
        let settings = Settings::load(&config)?;
        let project = settings.folder(&config)?;
        let old = checkout::check_out(&project, &old, &settings.app.share, "old")?;
        let new = checkout::check_out(&project, &new, &settings.app.share, "new")?;
        let result = crate::compare_versions(&settings, &old, &new, false)?;
        if result.changed {
            reports.push(result.report);
        }
    }
    if reports.is_empty() {
        return Ok(None);
    }
    let report = reports.join("\n");
    let file = checkout::data_folder(&folder)?.join("report.txt");
    fs::write(&file, &report)?;
    Ok(Some(message(&report, &file)))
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
