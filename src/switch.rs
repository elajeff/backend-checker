use std::path::{Path, PathBuf};
use std::{env, fs};

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

use crate::checkout::git;
use crate::commits;

/// Read with Git's own rules, so a project's setting goes before the one for everywhere.
const SETTING: &str = "backend-checker.auto";

/// Long enough for a slow build. The AI tools stop the check after that.
const TIMEOUT_SECONDS: u32 = 600;

/// An AI tool that can run a command when it has finished an answer.
struct Tool {
    name: &'static str,
    /// Environment variable with another path for `folder`.
    variable: Option<&'static str>,
    /// In the home folder.
    folder: &'static str,
    /// One of these is in `folder` if the tool has been used. If there are none, `folder` itself
    /// tells.
    traces: &'static [&'static str],
    file: &'static str,
    /// Has the events in `file`.
    key: &'static str,
    event: &'static str,
    /// When the user sends a message.
    asked_event: Option<&'static str>,
    /// Hook files need a version, general settings files don't.
    version: bool,
}

const TOOLS: [Tool; 6] = [
    Tool {
        name: "Claude Code",
        variable: Some("CLAUDE_CONFIG_DIR"),
        folder: ".claude",
        traces: &[],
        file: "settings.json",
        key: "hooks",
        event: "Stop",
        asked_event: Some("UserPromptSubmit"),
        version: false,
    },
    Tool {
        name: "Codex",
        variable: Some("CODEX_HOME"),
        folder: ".codex",
        traces: &[],
        file: "hooks.json",
        key: "hooks",
        event: "Stop",
        asked_event: Some("UserPromptSubmit"),
        version: false,
    },
    Tool {
        name: "Gemini CLI",
        variable: None,
        folder: ".gemini",
        // Antigravity uses the same folder.
        traces: &["settings.json"],
        file: "settings.json",
        key: "hooks",
        event: "AfterAgent",
        asked_event: None,
        version: false,
    },
    Tool {
        name: "Antigravity",
        variable: None,
        folder: ".gemini",
        traces: &["antigravity", "antigravity-cli", "antigravity-ide"],
        file: "config/hooks.json",
        // Every hook has a name of its own there.
        key: "backend-checker",
        event: "Stop",
        asked_event: None,
        version: false,
    },
    Tool {
        // Was called Cursor, and still uses that folder. The terminal version ignores what a hook
        // prints after an answer.
        name: "Grok Build (desktop)",
        variable: None,
        folder: ".cursor",
        traces: &[],
        file: "hooks.json",
        key: "hooks",
        event: "stop",
        asked_event: None,
        version: true,
    },
    Tool {
        name: "Copilot",
        variable: Some("COPILOT_HOME"),
        folder: ".copilot",
        traces: &[],
        file: "hooks/backend-checker.json",
        key: "hooks",
        event: "agentStop",
        asked_event: None,
        version: true,
    },
];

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
        let mut names = Vec::new();
        for tool in &TOOLS {
            if tool.is_used()? {
                tool.change_hook(true)?;
                names.push(tool.name);
            }
        }
        if names.is_empty() {
            bail!("found none of the AI tools this works with");
        }
        git(&folder, &["config", scope, SETTING, "true"])?;
        println!("Automatic checks are on {place}, for {}.", names.join(", "));
        println!("They only run in projects with a backend-checker.toml.");
        if names.contains(&"Codex") {
            println!("Codex runs new hooks only after you allow them. Type /hooks in Codex.");
        }
    } else {
        git(&folder, &["config", scope, SETTING, "false"])?;
        if !only_here {
            // One that can't be read doesn't keep the others on.
            let changed: Vec<_> = TOOLS.iter().map(|tool| tool.change_hook(false)).collect();
            changed.into_iter().collect::<Result<()>>()?;
        }
        println!("Automatic checks are off {place}.");
    }
    Ok(())
}

/// Whether checks run by themselves in this folder. With `plugin`, its hooks are there too.
pub fn text(folder: &Path, plugin: bool) -> Result<String> {
    let mut names = Vec::new();
    for tool in &TOOLS {
        let file = tool.folder()?.join(tool.file);
        if file.exists() && is_ours(&read(&file)?[tool.key][tool.event]) {
            names.push(tool.name);
        }
    }
    if plugin {
        names.push("the plugin");
    }
    if commits::is_on(folder) {
        names.push("commits in a terminal");
    }
    if names.is_empty() || !is_on(folder, plugin || commits::is_on(folder)) {
        return Ok("Automatic checks are off here.".into());
    }
    Ok(format!(
        "Automatic checks are on here, for {}.",
        names.join(", ")
    ))
}

/// Somebody who installs the plugin wants the checks, so there they only have to be not turned off.
pub fn is_on(folder: &Path, plugin: bool) -> bool {
    let value = git(folder, &["config", "--type=bool", "--get", SETTING]);
    value.map_or(plugin, |value| value == "true")
}

impl Tool {
    fn folder(&self) -> Result<PathBuf> {
        if let Some(folder) = self.variable.and_then(env::var_os) {
            return Ok(folder.into());
        }
        Ok(env::home_dir().context("no home folder")?.join(self.folder))
    }

    fn is_used(&self) -> Result<bool> {
        let folder = self.folder()?;
        Ok(match self.traces {
            [] => folder.exists(),
            traces => traces.iter().any(|name| folder.join(name).exists()),
        })
    }

    /// Adds the hook for this user or removes it. Other hooks and settings stay.
    fn change_hook(&self, add: bool) -> Result<()> {
        let file = self.folder()?.join(self.file);
        if !add && !file.exists() {
            return Ok(());
        }
        let mut settings = match file.exists() {
            true => read(&file)?,
            false if self.version => json!({ "version": 1 }),
            false => json!({}),
        };
        let before = settings.clone();
        let hooks = settings
            .as_object_mut()
            .with_context(|| format!("{} isn't a JSON object", file.display()))?
            .entry(self.key)
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .with_context(|| format!("`{}` in {} isn't an object", self.key, file.display()))?;
        let mut change = |event, entry| {
            self.replace_entry(hooks, event, entry)
                .with_context(|| format!("can't change {}", file.display()))
        };
        change(self.event, add.then(|| self.entry()).transpose()?)?;
        if let Some(event) = self.asked_event {
            let entry = |command| json!({ "hooks": [{ "type": "command", "command": command }] });
            let command = add.then(|| commands("auto-asked")).transpose()?;
            change(event, command.map(|(posix, _)| entry(posix)))?;
        }
        if hooks.is_empty() {
            settings.as_object_mut().unwrap().shift_remove(self.key);
        }

        // `settings.json` belongs to the tool, the others can go if there's nothing left in them.
        let empty = settings == json!({}) || settings == json!({ "version": 1 });
        if empty && !self.file.ends_with("settings.json") {
            fs::remove_file(&file)?;
        } else if settings != before {
            fs::create_dir_all(file.parent().unwrap())?;
            fs::write(&file, serde_json::to_string_pretty(&settings)? + "\n")
                .with_context(|| format!("can't write {}", file.display()))?;
        }
        Ok(())
    }

    fn replace_entry(
        &self,
        hooks: &mut Map<String, Value>,
        event: &str,
        entry: Option<Value>,
    ) -> Result<()> {
        let entries = hooks.entry(event).or_insert_with(|| json!([]));
        let entries = entries
            .as_array_mut()
            .with_context(|| format!("`{}.{event}` isn't a list", self.key))?;
        // Some tools have groups of hooks in the list, the others have the hooks themselves.
        entries.retain_mut(|entry| match entry.get_mut("hooks") {
            Some(Value::Array(group)) => {
                group.retain(|hook| !is_ours(hook));
                !group.is_empty()
            }
            _ => !is_ours(entry),
        });
        entries.extend(entry);
        if entries.is_empty() {
            hooks.shift_remove(event);
        }
        Ok(())
    }

    fn entry(&self) -> Result<Value> {
        let (posix, powershell) = commands("auto-check --json")?;
        // Gemini CLI and Grok Build use PowerShell on Windows.
        let command = if cfg!(windows) { &powershell } else { &posix };
        Ok(match self.name {
            // asyncRewake runs it in the background, and wakes Claude only if it exits with 2.
            // The other tools wait for the check.
            "Claude Code" => json!({ "hooks": [{
                "type": "command",
                "command": commands("auto-check")?.0,
                "asyncRewake": true,
                "timeout": TIMEOUT_SECONDS,
            }] }),
            "Codex" => json!({ "hooks": [{
                "type": "command",
                "command": posix,
                "timeout": TIMEOUT_SECONDS,
                "statusMessage": "Checking the backend",
            }] }),
            "Gemini CLI" => json!({ "hooks": [{
                "type": "command",
                "name": "backend-checker",
                "command": command,
                "timeout": TIMEOUT_SECONDS * 1000,
            }] }),
            "Antigravity" => json!({
                "type": "command",
                "command": posix,
                "timeout": TIMEOUT_SECONDS,
            }),
            "Grok Build (desktop)" => json!({ "command": command, "timeout": TIMEOUT_SECONDS }),
            _ => json!({
                "type": "command",
                "bash": posix,
                "powershell": powershell,
                "timeoutSec": TIMEOUT_SECONDS,
            }),
        })
    }
}

/// This program with `args`, for sh, Git Bash and cmd, and for PowerShell.
pub fn commands(args: &str) -> Result<(String, String)> {
    let program = env::current_exe()?.into_os_string().into_string();
    let program = program
        .map_err(|path| anyhow::anyhow!("the path of this program isn't valid text: {path:?}"))?;
    let program = match cfg!(windows) {
        true => program.replace('\\', "/"),
        false => program,
    };
    // Without quotes it works in every shell, whichever one a tool picks.
    let plain = |c: char| c.is_alphanumeric() || "/:._-".contains(c);
    Ok(match program.chars().all(plain) {
        true => (format!("{program} {args}"), format!("{program} {args}")),
        false => (
            format!("\"{program}\" {args}"),
            format!("& \"{program}\" {args}"),
        ),
    })
}

/// The path of the command changes when it's installed somewhere else.
fn is_ours(hook: &Value) -> bool {
    let text = hook.to_string();
    let is_command = |name| text.contains(name);
    is_command("backend-checker") && ["auto-check", "auto-asked"].into_iter().any(is_command)
}

fn read(file: &Path) -> Result<Value> {
    let text = fs::read_to_string(file)?;
    serde_json::from_str(&text).with_context(|| format!("can't read {}", file.display()))
}
