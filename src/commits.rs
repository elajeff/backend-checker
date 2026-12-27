//! Checks after commits, for edits that no AI tool made.

use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::{env, fs};

use anyhow::{Result, bail};

use crate::checkout::git;
use crate::switch;
use crate::{auto, check};

const COMMAND: &str = "commit-check";

/// The Git hook that runs after a commit, so it can't stop one.
fn hook(folder: &Path) -> Result<PathBuf> {
    let file = git(folder, &["rev-parse", "--git-path", "hooks/post-commit"])?;
    Ok(folder.join(file))
}

/// Turns them on or off in the current folder's project.
pub fn turn(on: bool) -> Result<()> {
    let folder = env::current_dir()?;
    let file = hook(&folder)?;
    let text = fs::read_to_string(&file).unwrap_or_default();
    let is_ours = text.contains(COMMAND);
    if !on {
        if is_ours {
            fs::remove_file(&file)?;
        }
        println!("Checks after commits are off in this project.");
        return Ok(());
    }
    if !switch::is_on(&folder, true) {
        bail!("automatic checks are off here. Turn them on first with `backend-checker auto on`");
    }
    let command = switch::commands(COMMAND)?.0;
    // Tools such as Husky keep the hooks of a project in Git, and write some files anew.
    let has_own_folder = git(&folder, &["config", "core.hooksPath"]).is_ok();
    if !is_ours && (has_own_folder || !text.is_empty()) {
        bail!(
            "this project has Git hooks of its own. Add this line to the one called post-commit:\n\n  \
             {command}"
        );
    }
    fs::create_dir_all(file.parent().unwrap())?;
    fs::write(&file, format!("#!/bin/sh\n{command}\n"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755))?;
    }
    println!(
        "Commits you make in a terminal are checked in this project. The commit is made first, so a \
         check never stops it."
    );
    Ok(())
}

pub fn is_on(folder: &Path) -> bool {
    let text = hook(folder).and_then(|file| Ok(fs::read_to_string(file)?));
    text.is_ok_and(|text| text.contains(COMMAND))
}

/// Asks after `init`. An AI can't answer for the user, so it gets the question to pass on.
pub fn offer() -> Result<()> {
    let question = "Also check after commits you make yourself in a terminal, without an AI? The \
                    commit is made first, so a check never stops it.";
    let command = "backend-checker auto on --commits";
    if !io::stdin().is_terminal() {
        println!("\nAsk the user this, and run `{command}` if they say yes:\n\n  {question}");
        return Ok(());
    }
    print!("\n{question} [y/N] ");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    match ["y", "yes"].contains(&answer.trim().to_lowercase().as_str()) {
        true => turn(true),
        false => {
            println!("`{command}` turns it on later.");
            Ok(())
        }
    }
}

/// Runs as the hook. Returns the exit code.
pub fn run() -> Result<u8> {
    let folder = env::current_dir()?;
    // Nobody would see what it prints in an editor. An AI tool gets a check of its own.
    if !io::stderr().is_terminal() || !switch::is_on(&folder, true) {
        return Ok(0);
    }
    // Each commit of a rebase would get one.
    let rebase = git(&folder, &["rev-parse", "--git-path", "rebase-merge"])?;
    if folder.join(rebase).exists() {
        return Ok(0);
    }
    let Some((old, configs)) = auto::edited_since(&folder, "HEAD~1")? else {
        return Ok(0);
    };
    println!("Checking the backend. The commit is made, so you can stop this with Ctrl+C.");
    let mut code = 0;
    for config in configs {
        code = code.max(check::check(&config, &old, false)?);
    }
    Ok(code)
}
