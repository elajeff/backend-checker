use std::path::{Path, PathBuf};
use std::{env, fs};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::checkout::git;

/// Read with Git's own rules, so a project's setting goes before the one for everywhere.
const SETTING: &str = "backend-checker.auto";

/// Long enough for a slow build. Claude Code stops the check after that.
const TIMEOUT_SECONDS: u32 = 600;

/// Turns automatic checks on or off, in every project or only in the current folder's.
pub fn turn(on: bool, only_here: bool) -> Result<()> {
    let folder = env::current_dir()?;
    let scope = if only_here { "--local" } else { "--global" };
    let place = if only_here {
        "in this project"
    } else {
        "everywhere"
    };
    if on {
        change_hooks(true)?;
        git(&folder, &["config", scope, SETTING, "true"])?;
        println!("Automatic checks are on {place}, after Claude Code edits something.");
        println!("They only run in projects with a backend-checker.toml.");
    } else {
        if !only_here {
            change_hooks(false)?;
        }
        git(&folder, &["config", scope, SETTING, "false"])?;
        println!("Automatic checks are off {place}.");
    }
    Ok(())
}

pub fn show() -> Result<()> {
    let file = claude_settings()?;
    let hook = file.exists()
        && read(&file)?["hooks"]["Stop"]
            .as_array()
            .is_some_and(|groups| {
                groups
                    .iter()
                    .filter_map(|group| group["hooks"].as_array())
                    .flatten()
                    .any(is_ours)
            });
    let on = hook && is_on(&env::current_dir()?);
    println!(
        "Automatic checks are {} here.",
        if on { "on" } else { "off" }
    );
    Ok(())
}

pub fn is_on(folder: &Path) -> bool {
    git(folder, &["config", "--type=bool", "--get", SETTING]).is_ok_and(|value| value == "true")
}

/// Adds the hook to Claude Code's settings for this user or removes it. Other hooks stay.
fn change_hooks(add: bool) -> Result<()> {
    let file = claude_settings()?;
    if !file.exists() {
        if !add {
            return Ok(());
        }
        if !file.parent().is_some_and(Path::exists) {
            bail!(
                "Claude Code isn't set up here, {} doesn't exist",
                file.display()
            );
        }
    }
    let mut settings = read(&file)?;
    let before = settings.clone();
    let hooks = object(&mut settings, "hooks")?;
    let stop = hooks.entry("Stop").or_insert_with(|| json!([]));
    let stop = stop.as_array_mut().context("`hooks.Stop` isn't a list")?;
    for group in stop.iter_mut() {
        if let Some(hooks) = group["hooks"].as_array_mut() {
            hooks.retain(|hook| !is_ours(hook));
        }
    }
    stop.retain(|group| group["hooks"] != json!([]));
    if add {
        // asyncRewake runs it in the background, and wakes Claude only if it exits with 2.
        stop.push(json!({ "hooks": [{
            "type": "command",
            "command": env::current_exe()?,
            "args": ["auto-check"],
            "asyncRewake": true,
            "timeout": TIMEOUT_SECONDS,
        }] }));
    }
    if stop.is_empty() {
        hooks.shift_remove("Stop");
    }
    if hooks.is_empty() {
        settings.as_object_mut().unwrap().shift_remove("hooks");
    }
    if settings != before {
        fs::write(&file, serde_json::to_string_pretty(&settings)? + "\n")
            .with_context(|| format!("can't write {}", file.display()))?;
    }
    Ok(())
}

fn object<'a>(
    settings: &'a mut Value,
    name: &str,
) -> Result<&'a mut serde_json::Map<String, Value>> {
    settings
        .as_object_mut()
        .context("Claude Code's settings aren't a JSON object")?
        .entry(name)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .with_context(|| format!("`{name}` in Claude Code's settings isn't an object"))
}

/// The path of the command changes when it's installed somewhere else.
fn is_ours(hook: &Value) -> bool {
    hook["args"] == json!(["auto-check"])
        && hook["command"]
            .as_str()
            .is_some_and(|command| command.contains("backend-checker"))
}

fn read(file: &Path) -> Result<Value> {
    if !file.exists() {
        return Ok(json!({}));
    }
    let text = fs::read_to_string(file)?;
    serde_json::from_str(&text).with_context(|| format!("can't read {}", file.display()))
}

fn claude_settings() -> Result<PathBuf> {
    let folder = match env::var_os("CLAUDE_CONFIG_DIR") {
        Some(folder) => folder.into(),
        None => env::home_dir().context("no home folder")?.join(".claude"),
    };
    Ok(folder.join("settings.json"))
}
