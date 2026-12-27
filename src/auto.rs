use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::accepted::{self, Accepted};
use crate::cause::Parts;
use crate::check::{Comparison, Failed, compare_versions};
use crate::checkout::{self, git};
use crate::compare::cut_at;
use crate::edits::{Edits, can_matter};
use crate::notes;
use crate::outside::ai_service;
use crate::settings::{App, Settings};
use crate::status;
use crate::switch;

/// The files as they were at the last automatic check. `refs/worktree` isn't shared between
/// worktrees and isn't pushed.
const CHECKED: &str = "refs/worktree/backend-checker";

/// After pulling or switching branches there can be hundreds.
const MOST_LINES: usize = 20;

/// What the user asked for since the last check, in the project's data folder.
const ASKED: &str = "asked.json";
const MOST_PROMPTS: usize = 5;
const LONGEST_PROMPT: usize = 2000;

/// Runs as a hook when an AI has finished its answer. The tool passes the hook's input on stdin.
/// Returns the exit code.
pub fn run(json: bool, plugin: bool) -> Result<u8> {
    let input: Value = serde_json::from_reader(io::stdin()).context("can't read the hook input")?;
    // Grok Build sends a status and Antigravity a reason. After an answer that was stopped, the
    // user doesn't want another one.
    let status = input["status"].as_str();
    let reason = input["terminationReason"].as_str();
    if status.is_some_and(|status| status != "completed")
        || matches!(reason, Some("USER_CANCELED" | "ERROR"))
    {
        return Ok(0);
    }
    let mut lines = Vec::new();
    let mut messages = Vec::new();
    for folder in folders(&input)? {
        if !switch::is_on(&folder, plugin) {
            continue;
        }
        // Antigravity has no event for it, and sends it now.
        if let Some(prompt) = input["lastUserInput"].as_str() {
            keep_prompt(&folder, prompt)?;
        }
        match check(&folder) {
            Ok(None) => {}
            Ok(Some(Found { line, message })) => {
                lines.push(line);
                messages.extend(message);
            }
            Err(error) => {
                lines.push("The backend couldn't be checked.".into());
                messages.push(format!(
                    "backend-checker couldn't check the last edit: {error:#}"
                ));
            }
        }
    }
    if lines.is_empty() {
        return Ok(0);
    }
    let line = lines.join(" ");
    // Codex and Gemini CLI show it by themselves. Claude Code only does that if it waits for the hook.
    let shows_lines = json
        && reason.is_none()
        && matches!(
            input["hook_event_name"].as_str(),
            Some("Stop" | "AfterAgent")
        );
    if messages.is_empty() && shows_lines {
        println!("{}", json!({ "systemMessage": line }));
        return Ok(0);
    }
    let text = match messages.is_empty() {
        true => format!(
            "The user wants to hear about every check of their backend. Tell them this, and nothing \
             else:\n\n{line}"
        ),
        false => format!(
            "Start your answer to the user with this line, as it is:\n\n{line}\n\n{}",
            messages.join("\n\n")
        ),
    };
    // Copilot folds away what the AI said before it used a tool, and doesn't show it again.
    let with_edit = format!(
        "{text}\n\nThe user may not see your last message anymore. Start the next one with a \
         sentence on what you changed."
    );
    // Grok Build also runs the hooks in Claude Code's settings, so the options don't tell who asks.
    if input.get("cursor_version").is_some() {
        println!("{}", json!({ "followup_message": text }));
    } else if reason.is_some() {
        println!("{}", json!({ "decision": "continue", "reason": with_edit }));
    } else if shows_lines {
        let answer = json!({ "decision": "block", "reason": with_edit, "systemMessage": line });
        println!("{answer}");
    } else if json {
        println!("{}", json!({ "decision": "block", "reason": with_edit }));
    } else {
        eprintln!("{text}");
        return Ok(2);
    }
    Ok(0)
}

/// The folders the AI works in. Grok Build has a list, and writes `/c:/project` on Windows.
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

/// Keeps what the user asked the AI for, until the next check. Runs as a hook when they send it.
pub fn asked(plugin: bool) -> Result<()> {
    let input: Value = serde_json::from_reader(io::stdin())?;
    let prompt = input["prompt"].as_str().unwrap_or_default();
    for folder in folders(&input)? {
        if switch::is_on(&folder, plugin) {
            keep_prompt(&folder, prompt)?;
        }
    }
    Ok(())
}

fn keep_prompt(folder: &Path, prompt: &str) -> Result<()> {
    let prompt = prompt.trim();
    // Tools send some messages of their own this way, such as `<task-notification>`.
    if prompt.is_empty() || prompt.starts_with('<') || find_settings(folder)?.is_empty() {
        return Ok(());
    }
    let file = checkout::data_folder(folder)?.join(ASKED);
    let mut prompts = read_prompts(&file);
    let prompt = cut_at(prompt, LONGEST_PROMPT);
    // With the plugin and `auto on`, the hook runs twice.
    if prompts.last() != Some(&prompt) {
        prompts.push(prompt);
    }
    let start = prompts.len().saturating_sub(MOST_PROMPTS);
    Ok(fs::write(file, json!(prompts[start..]).to_string())?)
}

fn read_prompts(file: &Path) -> Vec<String> {
    let text = fs::read_to_string(file).unwrap_or_default();
    serde_json::from_str(&text).unwrap_or_default()
}

/// What came out of a check.
struct Found {
    /// For the user.
    line: String,
    /// For the AI, if the backend does something else now or if the requests can't tell.
    message: Option<String>,
}

/// The settings files whose backend was edited since the last automatic check, and the version from
/// back then. That's `first` if there was none.
pub fn edited_since(folder: &Path, first: &str) -> Result<Option<(String, Vec<PathBuf>)>> {
    let old = git(folder, &["rev-parse", "--verify", CHECKED])
        .or_else(|_| git(folder, &["rev-parse", "--verify", first]));
    let Ok(old) = old else {
        return Ok(None);
    };
    let _lock = checkout::lock(folder)?;
    let new = checkout::snapshot(folder)?;
    git(folder, &["update-ref", CHECKED, &new])?;
    let mut edited = Vec::new();
    for config in find_settings(folder)? {
        let settings = Settings::load(&config)?;
        let files = watched(&settings, &config, &old, &new)?;
        if !settings.requests.is_empty() && files.lines().any(can_matter) {
            edited.push(config);
        }
    }
    Ok((!edited.is_empty()).then_some((old, edited)))
}

/// Checks what changed since the last automatic check, if anything did.
fn check(folder: &Path) -> Result<Option<Found>> {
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
    let edited = git(folder, &["diff", "--name-only", &old, &new])?;
    if edited.is_empty() {
        return Ok(None);
    }
    let asked = checkout::data_folder(folder)?.join(ASKED);
    let prompts = read_prompts(&asked);
    // The next check gets the ones that come from now on.
    let _ = fs::remove_file(asked);
    // Such as after the AI has added requests or accepted a change.
    let is_ours = |file: &str| {
        ["backend-checker.toml", "backend-checker.accepted.toml"]
            .iter()
            .any(|name| file.ends_with(name))
    };
    let only_settings = edited.lines().all(is_ours);

    let mut results = Vec::new();
    let mut without_requests = Vec::new();
    for config in configs {
        // Also if only the settings were edited, so the AI hears about a mistake in them.
        let settings = Settings::load(&config)?;
        if only_settings {
            continue;
        }
        if settings.requests.is_empty() {
            let edited = watched(&settings, &config, &old, &new)?;
            let edited: Vec<_> = edited.lines().filter(|file| can_matter(file)).collect();
            if !edited.is_empty() {
                without_requests.push(ask_for_first_requests(&settings, &config, &edited, &old));
            }
        } else if let Some(result) = compare(&settings, &config, &old, &new)? {
            results.push((config, result));
        }
    }
    if results.is_empty() {
        return Ok((!without_requests.is_empty()).then(|| Found {
            line: "Backend not checked yet, since there are no requests to send.".into(),
            message: Some(without_requests.join("\n\n")),
        }));
    }
    let compared = results.iter().map(|(_, result)| result);
    status::save(folder, compared.clone())?;
    let data = checkout::data_folder(folder)?;
    let changes = text(&results, &old, &data.join("report.txt"), &prompts)?;
    let failures = ask_about_failures(&results, &old, &data.join("failed.txt"))?;
    let not_checked = say_what_is_not_checked(&results, &data.join("not_checked.json"))?;
    let notes = say_what_is_worth_knowing(&results, &data)?;
    let messages = changes.into_iter().chain(not_checked).chain(failures);
    let ai_services = ask_about_ai_services(&results, &data.join("ai_services.json"))?;
    let messages = messages.chain(without_requests).chain(notes);
    let messages: Vec<_> = messages.chain(ai_services).collect();
    // Nobody expects a check after a new test.
    if messages.is_empty() && !edited.lines().any(can_matter) {
        return Ok(None);
    }
    Ok(Some(Found {
        line: status::line(compared),
        message: (!messages.is_empty()).then(|| messages.join("\n\n")),
    }))
}

/// The edited files, without the ones that aren't in `watch`.
fn watched(settings: &Settings, config: &Path, old: &str, new: &str) -> Result<String> {
    let mut diff = vec!["diff", "--name-only", old, new, "--"];
    diff.extend(settings.app.watch.iter().map(String::as_str));
    git(&settings.folder(config)?, &diff)
}

/// Compares two commits, unless nothing in `watch` was edited.
fn compare(settings: &Settings, config: &Path, old: &str, new: &str) -> Result<Option<Comparison>> {
    let App { share, watch, .. } = &settings.app;
    let project = settings.folder(config)?;
    if !watch.is_empty() && watched(settings, config, old, new)?.is_empty() {
        return Ok(None);
    }
    let before = checkout::check_out(&project, old, share, &[])?;
    let after = checkout::check_out(&project, new, share, &[&before])?;
    let edits = Edits::between(&project, old, new, watch)?;
    let parts = Parts::between(&project, old, new, watch)?;
    let accepted = Accepted::load(config, old)?;
    let folders = [&*before, &after];
    let result = compare_versions(settings, &project, folders, &edits, &parts, &accepted)?;
    accepted::save(config, &project, &result.changed)?;
    Ok(Some(result))
}

/// What to tell the AI, if anything. Every change goes into `file`.
fn text(
    results: &[(PathBuf, Comparison)],
    old: &str,
    file: &Path,
    prompts: &[String],
) -> Result<Option<String>> {
    let mut messages = Vec::new();
    let different = results.iter().filter(|(_, result)| result.is_different());
    let (short, full): (Vec<_>, Vec<_>) = different
        .map(|(_, result)| (result.report(false), result.report(true)))
        .unzip();
    if !short.is_empty() {
        fs::write(file, full.join("\n"))?;
        messages.push(message(&short.join("\n"), file, prompts));
    }
    for (config, result) in results {
        if !result.not_run.is_empty() {
            messages.push(ask_for_requests(&result.not_run, config, old));
        }
    }
    Ok((!messages.is_empty()).then(|| messages.join("\n\n")))
}

fn first_lines(lines: &[String]) -> String {
    let mut text = lines[..lines.len().min(MOST_LINES)].join("\n  ");
    if lines.len() > MOST_LINES {
        text += &format!("\n  and {} more", lines.len() - MOST_LINES);
    }
    text
}

/// `old` is the version from before the edit.
fn ask_for_first_requests(
    settings: &Settings,
    config: &Path,
    edited: &[&str],
    old: &str,
) -> String {
    let edited: Vec<_> = edited.iter().map(|file| file.to_string()).collect();
    let files = first_lines(&edited);
    let config = config.display();
    let mut text = format!(
        "\
backend-checker sends requests to the backend from before and after an edit, but {config} has none \
yet. The user wants the first ones. These files were just edited:

  {files}

"
    );
    if settings.database.is_none() {
        text += "\
- The file has no `[database]`. If the app uses one, add that first, or the requests change the \
user's own data.
";
    }
    if settings.app.openapi.is_some() {
        text += &format!(
            "\
- Run `backend-checker requests --config \"{config}\"`. It writes some from the app's own \
description of its routes. Then add what's missing.
"
        );
    }
    text += &format!(
        "\
- `backend-checker settings` prints how to write them and which ones are good to have. Take the \
routes from the code, starting with the ones that use the edited files. Use two users if the app \
has a login, so that a missing check on who's asking shows.
- Leave the backend's code as it is.

Then run this, which can take a minute or two, and correct requests that fail but shouldn't:

  backend-checker --config \"{config}\" --against {old}

At the end, tell the user in a few plain sentences how many requests there are now, which routes \
have none, and what the run shows about the edit."
    );
    text
}

/// `old` is the version from before the edit.
fn ask_for_requests(not_run: &[String], config: &Path, old: &str) -> String {
    let lines = first_lines(not_run);
    let config = config.display();
    format!(
        "\
backend-checker sends the requests in {config} to the backend from before and after the last \
edit. None of them ran these edited lines, so it can't tell what the edit does there:

  {lines}

The user wants requests for them. Add them at the end of that file, in the way the others are \
written, and don't change the others for this:
- Send what makes each line run. For a limit, send a value right at it and one just past it, but \
keep dates a few months away from it, since the file is used again later. For a page, ask for \
exactly as many items as there are. For an update, leave some fields out. For a rule about who's \
allowed, send it as somebody else too.
- Take ids and page cursors from earlier answers with `save` instead of making them up.
- If one is meant to fail, add the status it should get, such as `status = 404`.
- Leave out lines that no request can reach, such as a scheduled job.

Then run this, which can take a minute or two:

  backend-checker --config \"{config}\" --against {old}

If a line is still listed, its request doesn't reach it, so correct that request or delete it. \
At the end, tell the user in a few plain sentences what the run shows and which lines are still \
untested."
    )
}

/// Asks once for each service.
fn ask_about_ai_services(results: &[(PathBuf, Comparison)], file: &Path) -> Result<Option<String>> {
    let mut messages = Vec::new();
    for (config, result) in results {
        let services = result.held.iter().filter_map(|call| ai_service(call));
        let mut services: Vec<_> = services.map(String::from).collect();
        services.sort();
        services.dedup();
        let before = status::remember(file, config, &services)?;
        services.retain(|host| !before.contains(host));
        if services.is_empty() {
            continue;
        }
        messages.push(format!(
            "\
The backend asks an AI service, {}. In the check it only got an empty answer, so what it does with a \
real one isn't tested. At the end of your answer, ask the user if a check may really ask it. Tell \
them that it uses their key and costs one call for each different text the backend sends, and that \
the answer is kept on this computer and given to both versions. If they say yes, add this to [app] in \
{}, together with the hosts that are there already, and run the check again:

  save_answers = {services:?}",
            services.join(" and "),
            config.display()
        ));
    }
    Ok((!messages.is_empty()).then(|| messages.join("\n\n")))
}

/// Problems in the code as it is now, once each.
fn say_what_is_worth_knowing(
    results: &[(PathBuf, Comparison)],
    data: &Path,
) -> Result<Option<String>> {
    let mut notes = Vec::new();
    for (config, result) in results {
        notes.extend(notes::unknown(&result.notes, config, data)?);
    }
    if notes.is_empty() {
        return Ok(None);
    }
    Ok(Some(format!(
        "\
backend-checker also noticed this in the answers and queries of the backend. It can be older than \
the last edit, unless it says that it's new:

{}
Look each one up in the code, without changing anything. Leave out the ones that are meant to be \
like that. Tell the user about the others at the end of your answer, each like this:

**What it means for the people who use the app, in one plain sentence.**
If it was already there before this edit, or if the edit added it.
Where: the file and line that cause it
Fix: one short sentence

Then offer to fix them, and only do that after the user says yes. The user hears about each one \
only this time.",
        notes::text(&notes)
    )))
}

/// What couldn't be compared. What it said goes into `file`, so the AI hears about something that's
/// missing in the settings once and not after every edit.
fn say_what_is_not_checked(
    results: &[(PathBuf, Comparison)],
    file: &Path,
) -> Result<Option<String>> {
    let mut new = Vec::new();
    for (config, result) in results {
        let texts = &result.not_checked;
        let before = status::remember(file, config, texts)?;
        new.extend(texts.iter().filter(|text| !before.contains(text)).cloned());
    }
    Ok((!new.is_empty()).then(|| {
        format!(
            "backend-checker couldn't check all of the last edit. {}",
            new.join("\n")
        )
    }))
}

/// Asks about the requests that failed before the edit too. The ones it asked about go into `file`,
/// so the AI hears about each of them once and not after every edit.
fn ask_about_failures(
    results: &[(PathBuf, Comparison)],
    old: &str,
    file: &Path,
) -> Result<Option<String>> {
    if results.is_empty() {
        return Ok(None);
    }
    let asked = fs::read_to_string(file).unwrap_or_default();
    let entry = |config: &Path, request: &str| format!("{}\t{request}\n", config.display());
    let mut messages = Vec::new();
    // Without the ones that work by now, so it asks again if they break. The settings files that
    // weren't compared this time keep theirs.
    let is_compared = |line: &&str| {
        results
            .iter()
            .any(|(config, _)| line.starts_with(&entry(config, "")[..]))
    };
    let others = asked
        .split_inclusive('\n')
        .filter(|line| !is_compared(line));
    let mut still_failing: String = others.collect();
    for (config, result) in results {
        let (known, new): (Vec<_>, Vec<_>) = result
            .already_failed
            .iter()
            .partition(|failed| asked.contains(&entry(config, &failed.request)));
        let new = &new[..new.len().min(MOST_LINES)];
        for Failed { request, .. } in known.iter().chain(new) {
            still_failing += &entry(config, request);
        }
        if new.is_empty() {
            continue;
        }
        let lines: Vec<_> = new
            .iter()
            .map(|Failed { request, answer }| format!("{request} {answer}"))
            .collect();
        let lines = lines.join("\n  ");
        let config = config.display();
        let held = match result.held.is_empty() {
            true => String::new(),
            false => format!(
                "
- If it only fails because the app needs the real answer of one of these calls to other services, \
leave the request as it is and tell the user which call. The check holds them back and gives the \
app an empty answer. If the user adds the host to `save_answers` in `[app]`, it's asked once and the \
answer is kept:
  {}",
                first_lines(&result.held)
            ),
        };
        messages.push(format!(
            "\
backend-checker sends the requests in {config} to the backend from before and after an edit. These \
failed both times, so it can't tell what an edit does to the code after the error:

  {lines}

The user wants you to look into each of them, without changing the backend:
- If it's meant to fail, such as a login with a wrong password, add the status it gets to the \
request, such as `status = 401`.
- If the request is wrong, such as an old id or a missing field, correct the request.
- If the backend is wrong, leave the request and the code as they are, and tell the user in a few \
plain sentences what's wrong and where. They decide what to do about it.{held}

If you corrected a request, run this, which can take a minute or two:

  backend-checker --config \"{config}\" --against {old}

At the end, tell the user which requests you corrected or marked."
        ));
    }
    fs::write(file, still_failing)?;
    Ok((!messages.is_empty()).then(|| messages.join("\n\n")))
}

fn message(report: &str, file: &Path, prompts: &[String]) -> String {
    let asked = match prompts {
        [] => "the user's messages in this chat.".to_string(),
        _ => format!(
            "what the user wrote since the last check:\n\n{}\n",
            quoted(prompts)
        ),
    };
    let file = file.display();
    format!(
        "\
backend-checker ran by itself after the last edit. It sent the same requests to the backend from \
before and after the edit. These got another answer, ran other database queries, sent something \
else to another service or took longer. Every change is in {file}.

{report}

Now sort these changes into what the user asked for and what they didn't. Go by {asked}
- A change is only asked for if you can point to the words that ask for it.
- Start with the ones they didn't ask for, each like this:

**What somebody who uses the app will notice, in one plain sentence without technical words.**
You didn't ask for this.
Where: the file and line of the edit that does it
Fix: one short sentence

- Then the ones you're not sure about, one line each: \"Maybe not what you meant: ...\".
- Then all the ones they asked for in one line: \"As you asked: ...\". If there are no others, this \
line is enough.
- Don't leave any change out. If nobody will notice one, such as an extra query, say that.
- The report only names an edit if the change was gone without it. If it says `cause not found` or \
names none, write \"Where: not known\", and don't guess.
- They decide what to do about it, so leave the code as it is. If they say that a change is meant to \
be there, run `backend-checker accept \"<request>\" --note \"<their reason>\"`, with the request as it's \
written in the report. Don't run it before they say so."
    )
}

fn quoted(prompts: &[String]) -> String {
    let lines = prompts.iter().flat_map(|prompt| {
        let lines = prompt.lines().map(|line| format!("> {line}\n"));
        lines.chain(["\n".to_string()])
    });
    lines.collect::<String>().trim_end().to_string()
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
