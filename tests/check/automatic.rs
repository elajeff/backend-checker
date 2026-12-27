use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use crate::*;

/// Keeps the tests away from the settings of whoever runs them.
fn own_settings(project: &Project) -> [(&str, PathBuf); 6] {
    let home = project.0.join(".git/home");
    fs::create_dir_all(home.join(".claude")).unwrap();
    [
        ("GIT_CONFIG_GLOBAL", home.join("global-config")),
        ("CLAUDE_CONFIG_DIR", home.join(".claude")),
        ("CODEX_HOME", home.join(".codex")),
        ("COPILOT_HOME", home.join(".copilot")),
        ("USERPROFILE", home.clone()),
        ("HOME", home),
    ]
}

/// Runs `auto` with these arguments, and returns the line that says if it's on.
pub fn auto(project: &Project, args: &str) -> String {
    let run = |args: &str| {
        let output = Command::new(env!("CARGO_BIN_EXE_backend-checker"))
            .args(args.split_whitespace())
            .current_dir(&project.0)
            .envs(own_settings(project))
            .output()
            .unwrap();
        assert!(output.status.success(), "{args}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    run(&format!("auto {args}"));
    run("auto")
}

/// Runs the check a hook starts, as Claude Code would after an answer.
pub fn auto_check(project: &Project) -> (Option<i32>, String) {
    let input = serde_json::json!({ "hook_event_name": "Stop", "cwd": project.0 });
    let output = run_hook(project, &["auto-check"], &input);
    let text = String::from_utf8(output.stderr).unwrap();
    (output.status.code(), text)
}

/// What `auto_check` returns if the edit changed nothing.
fn nothing_changed() -> (Option<i32>, String) {
    let text = "The user wants to hear about every check of their backend. Tell them this, and \
                nothing else:\n\nBackend checked: 1 request, nothing changed.\n";
    (Some(2), text.into())
}

fn run_hook(project: &Project, args: &[&str], input: &serde_json::Value) -> Output {
    let mut check = Command::new(env!("CARGO_BIN_EXE_backend-checker"))
        .args(args)
        .envs(own_settings(project))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = check.stdin.take().unwrap();
    stdin.write_all(input.to_string().as_bytes()).unwrap();
    drop(stdin);
    check.wait_with_output().unwrap()
}

#[test]
fn automatic_checks_report_every_edit_once() {
    let project = Project::new("automatic", ITEMS, &item_routes(200));
    // The file is in Git, so it counts even if it's ignored.
    project.write(".git/info/exclude", "routes.json");
    auto(&project, "on");
    assert_eq!(auto_check(&project), (Some(0), String::new()));

    project.write("routes.json", &item_routes(500));
    let (code, text) = auto_check(&project);
    assert_eq!(code, Some(2));
    assert!(text.contains("GET /items\n  status 200 -> 500"), "{text}");
    assert_eq!(auto_check(&project), (Some(0), String::new()));

    // Edits that are committed right away count too, and only the new one is reported.
    project.write("routes.json", &item_routes(404));
    project.commit("second");
    let (code, text) = auto_check(&project);
    assert_eq!(code, Some(2));
    assert!(text.contains("GET /items\n  status 500 -> 404"), "{text}");

    project.write("backend-checker.toml", "not toml");
    assert_eq!(auto_check(&project).0, Some(2));
    assert_eq!(auto_check(&project), (Some(0), String::new()));
}

#[test]
fn automatic_checks_ask_for_the_first_requests() {
    let project = Project::new("first-requests", "", &item_routes(200));
    auto(&project, "on");
    project.write("notes.md", "Nothing the app reads.");
    assert_eq!(auto_check(&project), (Some(0), String::new()));

    project.write("routes.json", &item_routes(500));
    let (code, text) = auto_check(&project);
    assert_eq!(code, Some(2));
    assert!(text.contains("\n\n  routes.json\n\n"), "{text}");
    let command = text.lines().find(|line| line.contains("--against"));
    let commit = command.unwrap().rsplit(' ').next().unwrap();
    let config = project.0.join("backend-checker.toml");
    let settings = fs::read_to_string(&config).unwrap();
    fs::write(config, settings + ITEMS).unwrap();
    let output = project.run(&["--against", commit]);
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("status 200 -> 500"), "{text}");
}

#[test]
fn automatic_checks_quote_what_the_user_asked_for() {
    let project = Project::new("asked", ITEMS, &item_routes(200));
    auto(&project, "on");
    let ask = |prompt: &str| {
        let input = serde_json::json!({ "cwd": project.0, "prompt": prompt });
        let output = run_hook(&project, &["auto-asked"], &input);
        // Claude would get anything it prints.
        assert_eq!((output.status.code(), output.stdout), (Some(0), Vec::new()));
    };
    ask("Move the items\nto another file");
    assert_eq!(auto_check(&project), (Some(0), String::new()));
    ask("and rename them");
    project.write("routes.json", &item_routes(500));
    let (_, text) = auto_check(&project);
    let line = "\n\nBackend checked: 1 of 1 request changed.\n\n";
    assert!(text.contains(line), "{text}");
    let asked = "\n> Move the items\n> to another file\n\n> and rename them\n";
    assert!(text.contains(asked), "{text}");

    project.write("routes.json", &item_routes(404));
    let (_, text) = auto_check(&project);
    assert!(!text.contains("rename them"), "{text}");
}

#[test]
fn the_plugin_checks_unless_it_is_turned_off() {
    let project = Project::new("plugin", ITEMS, &item_routes(200));
    // As Antigravity sends it.
    let input = serde_json::json!({
        "cwd": project.0, "terminationReason": "DONE", "lastUserInput": "Hide the items",
    });
    let check = || {
        let output = run_hook(&project, &["auto-check", "--json", "--plugin"], &input);
        String::from_utf8(output.stdout).unwrap()
    };
    project.write("routes.json", &item_routes(404));
    let text = check();
    assert!(text.contains("> Hide the items"), "{text}");
    let config = project.0.join("backend-checker.toml");
    let args = ["status", "--plugin", "--config", config.to_str().unwrap()];
    let status = String::from_utf8(run_hook(&project, &args, &input).stdout).unwrap();
    assert!(status.contains("are on here, for the plugin."), "{status}");
    assert!(status.contains("1 of 1 request changed."), "{status}");
    assert!(status.contains("status 200 -> 404"), "{status}");

    auto(&project, "off --here");
    project.write("routes.json", &item_routes(500));
    assert_eq!(check(), "");
}

#[test]
fn automatic_checks_ask_once_about_a_request_that_already_failed() {
    let routes = |status: u16, edit: &str| {
        format!(
            r#"{{ "GET /health": {{ "status": 200 }}, "GET /broken": {{ "status": {status} }}, "GET /{edit}": {{}} }}"#
        )
    };
    let request = "[[request]]\nsend = \"GET /broken\"\n";
    let project = Project::new("ask", request, &routes(500, "a"));
    auto(&project, "on");
    project.write("routes.json", &routes(500, "b"));
    let (code, text) = auto_check(&project);
    assert_eq!(code, Some(2));
    assert!(text.contains("\n  GET /broken: 500"), "{text}");
    project.write("routes.json", &routes(500, "c"));
    assert_eq!(auto_check(&project), nothing_changed());
}

#[test]
fn automatic_checks_ask_once_for_each_settings_file() {
    let routes = |edit: &str| {
        format!(
            r#"{{ "GET /health": {{ "status": 200 }}, "GET /broken": {{ "status": 500 }}, "GET /{edit}": {{}} }}"#
        )
    };
    let request = "watch = [\"routes.json\"]\n[[request]]\nsend = \"GET /broken\"\n";
    let project = Project::new("ask-two", request, &routes("a"));
    for folder in ["one", "two"] {
        fs::create_dir(project.0.join(folder)).unwrap();
        for file in ["backend-checker.toml", "routes.json"] {
            fs::copy(project.0.join(file), project.0.join(folder).join(file)).unwrap();
        }
    }
    fs::remove_file(project.0.join("backend-checker.toml")).unwrap();
    project.commit("folders");
    auto(&project, "on");
    for (folder, edit, is_asked) in [("one", "b", true), ("two", "b", true), ("one", "c", false)] {
        project.write(&format!("{folder}/routes.json"), &routes(edit));
        let (_, text) = auto_check(&project);
        assert_eq!(text.contains("GET /broken"), is_asked, "{text}");
    }
}

#[test]
fn automatic_checks_say_once_what_cannot_be_compared() {
    let routes = |edit: &str| {
        format!(
            r#"{{ "GET /health": {{ "status": 200 }}, "GET /user": {{ "status": 200 }}, "GET /{edit}": {{}} }}"#
        )
    };
    let request = "[[request]]\nsend = \"GET /user\"\nsave = { id = \"id\" }\n";
    let project = Project::new("say-once", request, &routes("a"));
    auto(&project, "on");
    for (edit, is_said) in [("b", true), ("c", false)] {
        project.write("routes.json", &routes(edit));
        let (_, text) = auto_check(&project);
        assert_eq!(text.contains("No id in the answer"), is_said, "{text}");
        assert!(text.contains("not all of it could be compared"), "{text}");
    }
}

#[test]
fn automatic_checks_say_when_they_cannot_follow_an_edit() {
    let project = Project::new("not-followed", ITEMS, &item_routes(200));
    auto(&project, "on");
    project.write("notes.test.ts", "test()\n");
    assert_eq!(auto_check(&project), (Some(0), String::new()));

    project.write("notes.ts", "save('new')\n");
    let (code, text) = auto_check(&project);
    assert_eq!(code, Some(2));
    let line = "\n\nBackend checked: 1 request, nothing changed, but it can't tell if the edit was tried.\n";
    assert!(text.ends_with(line), "{text}");
    assert_eq!(auto_check(&project), (Some(0), String::new()));

    let output = project.check();
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        text,
        "0 of 1 requests changed\n\nCan't tell if a request ran the edits in these files:\n  notes.ts\nEdited lines are only followed in Java, in Python 3.12 or newer, and in Node if the build has source maps and isn't minified.\n"
    );
}

#[test]
fn automatic_checks_see_edits_committed_in_the_same_answer() {
    let project = Project::new("committed", ITEMS, &item_routes(200));
    auto(&project, "on");
    assert_eq!(auto_check(&project), (Some(0), String::new()));
    project.write("routes.json", &item_routes(500));
    project.git("-c user.name=test -c user.email=test@example.com commit --quiet -a -m second");
    assert_eq!(auto_check(&project).0, Some(2));
}

#[test]
fn automatic_checks_build_only_the_new_version() {
    let request = "build = \"echo built>> builds\"\n[[request]]\nsend = \"GET /items\"\n";
    let project = Project::new("builds", request, &item_routes(200));
    auto(&project, "on");
    for (status, expected) in [(500, 2), (404, 3), (403, 4)] {
        project.write("routes.json", &item_routes(status));
        assert_eq!(auto_check(&project).0, Some(2));
        let builds = ["a", "b"].map(|copy| {
            let file = format!(".git/backend-checker/{copy}/builds");
            fs::read_to_string(project.0.join(file)).unwrap()
        });
        assert_eq!(builds.concat().lines().count(), expected, "{status}");
    }
}

#[test]
fn automatic_checks_skip_edits_outside_the_watched_paths() {
    let request = "watch = [\"src\"]\n[[request]]\nsend = \"GET /items\"\n";
    let project = Project::new("watched", request, &item_routes(200));
    auto(&project, "on");
    project.write("routes.json", &item_routes(403));
    assert_eq!(auto_check(&project), (Some(0), String::new()));
    fs::create_dir(project.0.join("src")).unwrap();
    project.write("src/notes", "edited");
    project.write("routes.json", &item_routes(200));
    assert_eq!(auto_check(&project).0, Some(2));
}

#[test]
fn automatic_checks_answer_each_tool_in_its_format() {
    let project = Project::new("formats", ITEMS, &item_routes(200));
    auto(&project, "on");
    let answer = |args: &[&str], input: serde_json::Value| -> serde_json::Value {
        let output = run_hook(&project, args, &input);
        assert_eq!(output.status.code(), Some(0));
        serde_json::from_slice(&output.stdout).unwrap_or_default()
    };

    project.write("routes.json", &item_routes(500));
    let text = answer(
        &["auto-check", "--json"],
        serde_json::json!({ "cwd": project.0 }),
    );
    assert_eq!(text["decision"], "block");
    assert!(
        text["reason"]
            .as_str()
            .unwrap()
            .contains("status 200 -> 500")
    );

    // Grok Build may use the hook that's meant for Claude Code.
    let mut root = project.0.to_str().unwrap().replace('\\', "/");
    if cfg!(windows) {
        root.insert(0, '/');
    }
    let cursor = |status| serde_json::json!({ "cursor_version": "3.0", "workspace_roots": [root], "status": status });
    project.write("routes.json", &item_routes(404));
    assert_eq!(
        answer(&["auto-check"], cursor("aborted")),
        serde_json::Value::Null
    );
    let text = answer(&["auto-check"], cursor("completed"));
    assert!(
        text["followup_message"]
            .as_str()
            .unwrap()
            .contains("status 500 -> 404")
    );

    let antigravity = |reason| serde_json::json!({ "cwd": project.0, "terminationReason": reason });
    project.write("routes.json", &item_routes(410));
    assert_eq!(
        answer(&["auto-check", "--json"], antigravity("USER_CANCELED")),
        serde_json::Value::Null
    );
    let text = answer(&["auto-check", "--json"], antigravity("NO_TOOL_CALL"));
    assert_eq!(text["decision"], "continue");
    assert!(
        text["reason"]
            .as_str()
            .unwrap()
            .contains("status 404 -> 410")
    );

    // Codex shows the line itself, so the AI doesn't have to answer.
    project.write("routes.json", &item_routes(200));
    auto_check(&project);
    project.write("routes.json", &(item_routes(200) + "\n"));
    let text = answer(
        &["auto-check", "--json"],
        serde_json::json!({ "cwd": project.0, "hook_event_name": "Stop" }),
    );
    assert_eq!(
        text,
        serde_json::json!({ "systemMessage": "Backend checked: 1 request, nothing changed." })
    );
}

#[test]
fn automatic_checks_can_be_turned_off() {
    let project = Project::new("switch", "", r#"{ "GET /health": { "status": 200 } }"#);
    // Every check would fail and say so.
    project.write("backend-checker.toml", "not toml");
    let other = r#"{
  "model": "opus",
  "hooks": {
    "Stop": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "say done"
          }
        ]
      }
    ]
  },
  "env": {}
}
"#;
    let home = project.0.join(".git/home");
    // Antigravity took over the folder of Gemini CLI.
    let folders = [
        ".claude",
        ".codex",
        ".gemini/antigravity-cli",
        ".cursor",
        ".copilot",
    ];
    for folder in folders {
        fs::create_dir_all(home.join(folder)).unwrap();
    }
    fs::write(home.join(".claude/settings.json"), other).unwrap();
    let cursor = "{\n  \"version\": 1,\n  \"hooks\": {\n    \"stop\": [\n      {\n        \"command\": \"./audit.sh\"\n      }\n    ]\n  }\n}\n";
    fs::write(home.join(".cursor/hooks.json"), cursor).unwrap();
    let read = |file: &str| fs::read_to_string(home.join(file)).unwrap();
    let (on, off) = (
        "Automatic checks are on here, for Claude Code, Codex, Antigravity, Grok Build (desktop), Copilot.\n",
        "Automatic checks are off here.\n",
    );

    assert_eq!(auto(&project, ""), off);
    assert_eq!(auto_check(&project).0, Some(0));
    assert_eq!(auto(&project, "on"), on);
    assert_eq!(auto(&project, "on"), on);
    assert_eq!(
        read(".claude/settings.json").matches("auto-check").count(),
        1
    );
    assert!(read(".claude/settings.json").contains("say done"));
    assert_eq!(read(".cursor/hooks.json").matches("auto-check").count(), 1);
    assert!(read(".cursor/hooks.json").contains("audit.sh"));
    let antigravity: serde_json::Value =
        serde_json::from_str(&read(".gemini/config/hooks.json")).unwrap();
    let hook = &antigravity["backend-checker"]["Stop"][0];
    assert!(hook["command"].as_str().unwrap().contains("auto-check"));
    assert!(!home.join(".gemini/settings.json").exists());
    assert_eq!(auto(&project, "off --here"), off);
    assert_eq!(auto_check(&project).0, Some(0));
    assert_eq!(auto(&project, "on --here"), on);
    assert_eq!(auto_check(&project).0, Some(2));
    assert_eq!(auto(&project, "off"), off);
    assert_eq!(read(".claude/settings.json"), other);
    assert_eq!(read(".cursor/hooks.json"), cursor);
    assert!(!home.join(".codex/hooks.json").exists());
    assert!(!home.join(".gemini/config/hooks.json").exists());
    assert!(!home.join(".copilot/hooks/backend-checker.json").exists());

    // A file that can't be read keeps only that hook.
    assert_eq!(auto(&project, "on"), on);
    fs::write(home.join(".claude/settings.json"), "{").unwrap();
    let mut off = Command::new(env!("CARGO_BIN_EXE_backend-checker"));
    let off = off.args(["auto", "off"]).current_dir(&project.0);
    let output = off.envs(own_settings(&project)).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(!home.join(".codex/hooks.json").exists());
    assert_eq!(read("global-config").matches("auto = false").count(), 1);
}

#[test]
fn a_hook_for_commits_leaves_other_hooks_alone() {
    let project = Project::new("commits", ITEMS, &item_routes(200));
    let hook = project.0.join(".git/hooks/post-commit");
    assert!(auto(&project, "on --commits").contains("on here, for commits in a terminal"));
    assert!(fs::read_to_string(&hook).unwrap().contains(" commit-check"));
    // Nobody would see a report here, and the commit has to work anyway.
    project.write("routes.json", &item_routes(500));
    project.commit("second");
    assert!(auto(&project, "off --commits").contains("off here"));
    assert!(!hook.exists());

    fs::write(&hook, "#!/bin/sh\n").unwrap();
    let output = project.run(&["auto", "on", "--commits"]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(fs::read_to_string(&hook).unwrap(), "#!/bin/sh\n");
}
