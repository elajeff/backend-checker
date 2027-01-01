mod accepted;
mod automatic;
mod cause;
mod database;
mod files;
mod find;
mod init;
mod lines;
mod mysql;
mod notes;
mod outside;
mod record;
mod redis;
mod routes;
mod socket;
mod sqlite;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output};
use std::time::{Duration, Instant};

/// For tests that need any request.
const HEALTH: &str = "[[request]]\nsend = \"GET /health\"\n";

/// For the routes of `item_routes`.
const ITEMS: &str = "[[request]]\nsend = \"GET /items\"\n";

/// A Git repository with a settings file and the test app's routes, all committed.
struct Project(PathBuf);

impl Project {
    fn new(name: &str, requests: &str, routes: &str) -> Self {
        let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        let settings = format!(
            "[app]\nstart = '\"{}\"'\nready = \"/health\"\nready_seconds = 30\nenv = {{ PORT = \"{{port}}\" }}\n{requests}",
            test_app().display()
        );
        fs::write(folder.join("backend-checker.toml"), settings).unwrap();
        fs::write(folder.join("routes.json"), routes).unwrap();
        let project = Self(folder);
        project.git("init --quiet");
        project.commit("first");
        project
    }

    fn git(&self, args: &str) {
        let mut git = Command::new("git");
        git.args(args.split(' ')).current_dir(&self.0);
        assert!(git.status().unwrap().success(), "git {args}");
    }

    fn commit(&self, message: &str) {
        self.git("add .");
        self.git(&format!(
            "-c user.name=test -c user.email=test@example.com commit --quiet -m {message}"
        ));
    }

    /// Replaces the line in the settings that starts the test app.
    fn start_with(&self, lines: &str) {
        let settings = fs::read_to_string(self.0.join("backend-checker.toml")).unwrap();
        let start = format!("start = '\"{}\"'", test_app().display());
        self.write("backend-checker.toml", &settings.replace(&start, lines));
    }

    fn write(&self, file: &str, text: &str) {
        fs::write(self.0.join(file), text).unwrap();
    }

    /// Whether the app that was started in `folder` answers on its port. By then the port can belong
    /// to the app of another test.
    fn is_running(&self, folder: &str) -> bool {
        let folder = self.0.join(folder);
        let port = fs::read_to_string(folder.join("port.txt")).unwrap_or_default();
        let answer = ureq::get(format!("http://127.0.0.1:{port}/folder")).call();
        answer.is_ok_and(|mut answer| {
            let text = answer.body_mut().read_to_string().unwrap();
            serde_json::from_str::<PathBuf>(&text).is_ok_and(|other| other == folder)
        })
    }

    fn check(&self) -> Output {
        self.run(&[])
    }

    fn run(&self, args: &[&str]) -> Output {
        let output = Command::new(env!("CARGO_BIN_EXE_backend-checker"))
            .args(args)
            .current_dir(&self.0)
            // GitHub sets it for the tests too.
            .env_remove("CI")
            .output()
            .unwrap();
        // Only shown if the test fails.
        eprint!("{}", String::from_utf8_lossy(&output.stderr));
        output
    }
}

/// Both streams of a check, since errors and progress go to the other one.
fn printed(output: &Output) -> String {
    String::from_utf8([&output.stdout[..], &output.stderr].concat()).unwrap()
}

/// The report without the edits its changes come from, for tests about something else.
fn without_causes(text: &[u8]) -> String {
    let text = String::from_utf8(text.to_vec()).unwrap();
    let paragraphs = text.split("\n\n");
    let others = paragraphs.filter(|text| !text.starts_with("It doesn't happen without"));
    let lines: Vec<_> = others
        .map(|text| {
            let lines = text
                .lines()
                .filter(|line| !line.starts_with("  because of "));
            lines.collect::<Vec<_>>().join("\n")
        })
        .collect();
    lines.join("\n\n").trim_end().to_string() + "\n"
}

/// `cargo test` builds the examples into a folder next to the command.
fn test_app() -> PathBuf {
    let command = Path::new(env!("CARGO_BIN_EXE_backend-checker"));
    let name = format!("test_app{}", std::env::consts::EXE_SUFFIX);
    command.with_file_name("examples").join(name)
}

#[test]
fn shows_the_output_of_an_app_that_stops_early() {
    let project = Project::new("stops-early", HEALTH, "not json");
    let output = project.check();
    let text = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(text.contains("the app stopped early"), "{text}");
    assert!(text.contains("panicked"), "{text}");
}

#[test]
fn signs_in_and_reuses_what_the_answers_gave() {
    // Every status is different in the new version, so each one shows up in the output. A request
    // that went out wrong gets a 401 from both.
    let routes = r#"{
            "GET /health": { "status": 200 },
            "POST /login": {
                "status": 200, "needs": "name=ria%20%26%20co", "cookie": "session=s1; HttpOnly",
                "body": { "user": { "token": "abc" }, "items": [{ "id": 7 }] }
            },
            "DELETE /items/7": { "status": 204, "needs": "{\"reason\":\"old\"}" },
            "GET /me": { "status": 200, "needs": "session=s1" },
            "GET /items": { "status": 200, "needs": "Token abc" },
            "GET /crash": { "status": 0 }
        }"#;
    let project = Project::new(
        "signs-in",
        r#"
        [users.ria]
        headers = { Authorization = "Token {token}" }

        [[request]]
        send = "POST /login"
        as = "ria-signing-in"
        form = { name = "ria & co" }
        save = { token = "user.token", first = "items.0.id" }

        [users.ria-signing-in]
        headers = {}

        [[request]]
        send = "DELETE /items/{first}"
        as = "ria"
        body = { reason = "old" }
        repeat = 2

        [[request]]
        send = "GET /me"
        as = "ria-signing-in"

        [[request]]
        send = "GET /items"
        as = "ria"

        [[request]]
        send = "GET /crash"
        "#,
        routes,
    );
    project.write(
        "routes.json",
        &routes
            .replace("status\": 200", "status\": 203")
            .replace("status\": 204", "status\": 202")
            .replace("status\": 0", "status\": 500"),
    );
    let output = project.check();
    let text = without_causes(printed(&output).as_bytes());
    let lines: Vec<_> = text
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with("  answer:"))
        .collect();
    assert_eq!(
        lines,
        [
            "POST /login as ria-signing-in",
            "GET /me as ria-signing-in",
            "GET /items as ria",
            "  status 200 -> 203",
            "DELETE /items/{first} as ria (2 times)",
            "  status 204 -> 202",
            "GET /crash",
            "  status no answer -> 500",
            "6 of 6 requests changed",
            "These already failed before the edit:",
            "  GET /crash: no answer Peer disconnected",
            "If one is meant to fail, add the status to it, such as `status = 404`.",
        ]
    );
}

#[test]
fn compares_with_the_last_commit() {
    let routes = r#"{
        "GET /folder": { "status": 200, "body": "{folder}" },
        "GET /health": { "status": 200 },
        "GET /items": { "status": 200 }
    }"#;
    let project = Project::new("last-commit", ITEMS, routes);
    let edited = routes.replace(r#"items": { "status": 200"#, r#"items": { "status": 500"#);
    project.write("routes.json", &edited);
    let output = project.check();
    let text = without_causes(printed(&output).as_bytes());
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        text,
        "GET /items\n  status 200 -> 500\n\n1 of 1 requests changed\n"
    );

    for folder in ["", ".git/backend-checker/a"] {
        assert!(!project.is_running(folder), "{folder}");
    }
}

#[test]
fn names_requests_that_miss_a_value_of_the_new_version() {
    let requests = "[[request]]\nsend = \"POST /notes\"\nsave = { note = \"id\" }\n[[request]]\nsend = \"GET /notes/{note}\"\n";
    let routes = r#"{
        "GET /health": { "status": 200 },
        "POST /notes": { "status": 201, "body": { "id": 7 } },
        "GET /notes/7": { "status": 200 }
    }"#;
    let project = Project::new("missing-new-value", requests, routes);
    project.write(
        "routes.json",
        &routes.replace(r#"201, "body": { "id": 7 }"#, r#"500, "body": "broken""#),
    );
    let text = without_causes(&project.check().stdout);
    assert_eq!(
        text,
        "\
POST /notes
  status 201 -> 500
  answer: {\"id\":7} -> \"broken\"

The new answers don't have note, so these couldn't be compared:
  GET /notes/{note}

2 of 2 requests changed

Add --full to see every change.
"
    );
}

#[test]
fn lists_requests_that_got_slower() {
    let project = Project::new("slower", ITEMS, &item_routes(200));
    let slow =
        item_routes(200).replace("\"status\": 200 } }", "\"status\": 200, \"wait\": 1000 } }");
    project.write("routes.json", &slow);
    let output = project.check();
    let text = String::from_utf8(output.stdout).unwrap();
    let start = "0 of 1 requests changed\n\nSlower than before:\n  GET /items: ";
    assert!(text.starts_with(start), "{text}");
    assert_eq!(output.status.code(), Some(1));
}

#[test]
fn lists_requests_that_already_failed() {
    let routes = r#"{
        "GET /health": { "status": 200 },
        "GET /wrong": { "status": 400, "body": "no title" },
        "GET /broken": { "status": 500, "body": "no table" },
        "GET /hidden": { "status": 404 },
        "GET /fixed": { "status": 500 }
    }"#;
    let requests = "[[request]]\nsend = \"GET /wrong\"\n\
        [[request]]\nsend = \"GET /broken\"\nrepeat = 2\n\
        [[request]]\nsend = \"GET /hidden\"\nstatus = 404\n\
        [[request]]\nsend = \"GET /fixed\"\n";
    let project = Project::new("failed", requests, routes);
    let fixed = routes.replace("fixed\": { \"status\": 500", "fixed\": { \"status\": 200");
    project.write("routes.json", &fixed);
    let text = without_causes(&project.check().stdout);
    assert_eq!(
        text,
        "GET /fixed
  status 500 -> 200

1 of 5 requests changed

These already failed before the edit:
  GET /broken (2 times): 500 \"no table\"
  GET /wrong: 400 \"no title\"
If one is meant to fail, add the status to it, such as `status = 404`.
"
    );
}

#[test]
fn stops_when_a_version_keeps_hanging() {
    let requests = format!("answer_seconds = 1\n{ITEMS}repeat = 5\n");
    let project = Project::new("hanging", &requests, &item_routes(200));
    let hanging = item_routes(200).replace("\"status\": 200 } }", "\"hang\": true } }");
    project.write("routes.json", &hanging);
    let output = project.check();
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(1), "{text}");
    let end = "The new version left 3 requests without an answer for 1 seconds, so the last 2 weren't sent.\n";
    assert!(text.contains("status 200 -> no answer"), "{text}");
    assert!(text.ends_with(end), "{text}");
}

#[test]
fn goes_on_when_a_value_is_missing() {
    let requests = "[[request]]\nsend = \"POST /notes\"\nsave = { note = \"id\" }\n[[request]]\nsend = \"GET /notes/{note}\"\n[[request]]\nsend = \"GET /items\"\n";
    let routes = r#"{
        "GET /health": { "status": 200 },
        "POST /notes": { "status": 500, "body": "broken" },
        "GET /items": { "status": 200 }
    }"#;
    let project = Project::new("missing-value", requests, routes);
    let missing = "No note in the answer to `POST /notes`, so the requests that use it couldn't be checked:\n  500 \"broken\"\n";
    let output = project.check();
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(text, format!("0 of 3 requests changed\n\n{missing}"));
    assert_eq!(output.status.code(), Some(2));
    project.write("new.txt", "");
    assert_eq!(project.run(&["find", "HEAD"]).status.code(), Some(2));

    project.write(
        "routes.json",
        &routes.replace(r#"items": { "status": 200"#, r#"items": { "status": 404"#),
    );
    let output = project.check();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.starts_with("GET /items\n  status 200 -> 404\n"));
    assert!(text.ends_with(missing), "{text}");
    assert_eq!(output.status.code(), Some(1));
}

#[test]
fn reports_an_id_from_the_data_that_changed() {
    let routes = r#"{
        "GET /health": { "status": 200 },
        "GET /me": { "status": 200, "body": { "id": "11111111-1f7e-4c8e-9d43-0c9a5b8f2a11" } }
    }"#;
    let project = Project::new("wrong-id", "[[request]]\nsend = \"GET /me\"\n", routes);
    project.write("routes.json", &routes.replace("11111111", "22222222"));
    let output = project.check();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.starts_with("GET /me\n  id: \"11111111-"), "{text}");
}

#[test]
fn shares_files_that_are_not_in_git() {
    let project = Project::new("shares", HEALTH, "{}");
    project.git("rm --quiet --cached routes.json");
    project.git("-c user.name=test -c user.email=test@example.com commit --quiet -m second");
    project.write("routes.json", r#"{ "GET /health": { "status": 200 } }"#);
    fs::create_dir(project.0.join("packages")).unwrap();
    project.write("packages/one.txt", "1");
    fs::create_dir(project.0.join("instance")).unwrap();
    project.write("instance/config.py", "");
    let settings = fs::read_to_string(project.0.join("backend-checker.toml")).unwrap();
    let list = if cfg!(windows) { "set" } else { "env" };
    let share = format!(
        "[app]\nshare = [\"routes.json\", \"packages\", \"instance/config.py\"]\nbuild = \"{list} > built.txt\""
    );
    let settings = settings.replace("[app]", &share);

    // The second run finds the copy and the link from the first one, and builds with the new key.
    for key in ["real", "test"] {
        let env = format!("env = {{ KEY = \"{key}\",");
        project.write("backend-checker.toml", &settings.replace("env = {", &env));
        let output = project.check();
        let text = String::from_utf8(output.stderr).unwrap();
        assert!(output.status.success(), "{text}");
    }
    let old = project.0.join(".git/backend-checker/a");
    assert_eq!(
        fs::read_to_string(old.join("packages/one.txt")).unwrap(),
        "1"
    );
    // Next.js only follows the links into this folder.
    let built = fs::read_to_string(old.join("built.txt")).unwrap();
    let value = |name: &str| built.lines().find_map(|line| line.strip_prefix(name));
    let root = value("NEXT_PRIVATE_OUTPUT_TRACE_ROOT=").unwrap();
    let root = Path::new(root).canonicalize().unwrap();
    assert_eq!(root, project.0.canonicalize().unwrap());
    assert_eq!((value("KEY="), value("PORT=")), (Some("test"), None));
    assert_eq!(value("NX_SKIP_NX_CACHE="), Some("true"));
    // pnpm would write through the link into the project's own packages.
    let pnpm = value("pnpm_config_verify_deps_before_run=");
    assert_eq!(pnpm, Some("false"));

    let moved = project.0.with_file_name("shares-moved");
    let _ = fs::remove_dir_all(&moved);
    fs::rename(&project.0, &moved).unwrap();
    let project = Project(moved);
    let output = project.check();
    assert!(output.status.success(), "{}", printed(&output));
    let shared = project.0.join(".git/backend-checker/a/packages/one.txt");
    assert!(shared.exists());
}

#[test]
fn ignores_the_folder_a_version_runs_in() {
    let routes = r#"{
        "GET /health": { "status": 200 },
        "GET /items": { "status": 500, "body": "can't open {folder}/items.txt" }
    }"#;
    let request = "[[request]]\nsend = \"GET /items\"\nstatus = 500\n";
    let output = Project::new("folder", request, routes).check();
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(text, "0 of 1 requests changed\n");
}

/// Such as in an error from a package, since both versions use the project's own `node_modules`.
#[test]
fn ignores_the_folder_of_the_project_in_a_worktree() {
    let project = Project::new("worktree", ITEMS, "{}");
    project.git("worktree add --quiet --detach .git/linked");
    let linked = Project(project.0.join(".git/linked"));
    let path = linked.0.display().to_string().replace('\\', "/");
    let routes = item_routes(200).replace(
        r#""status": 200 } }"#,
        &format!(r#""status": 200, "body": "{path}/node_modules" }} }}"#),
    );
    linked.write("routes.json", &routes);
    linked.git("-c user.name=test -c user.email=test@example.com commit --quiet -a -m routes");
    let text = String::from_utf8(linked.check().stdout).unwrap();
    assert_eq!(text, "0 of 1 requests changed\n");
}

#[test]
fn does_not_wait_for_what_a_build_leaves_running() {
    let build = match cfg!(windows) {
        // In another folder, or the next `cargo test` can't delete this one.
        true => "start /b /d %SystemRoot% ping -n 30 127.0.0.1",
        false => "sleep 30 &",
    };
    let settings = format!("build = \"{build}\"\n{HEALTH}");
    let project = Project::new("daemon", &settings, &item_routes(200));
    let started = Instant::now();
    assert!(project.check().status.success());
    assert!(started.elapsed() < Duration::from_secs(25));
}

/// A check that waits for an answer from its app.
fn start_hanging(name: &str) -> (Project, Child) {
    let routes = r#"{
        "GET /folder": { "status": 200, "body": "{folder}" },
        "GET /health": { "status": 200 },
        "GET /slow": { "hang": true }
    }"#;
    let request = "[[request]]\nsend = \"GET /slow\"\n";
    let project = Project::new(name, request, routes);
    let mut check = Command::new(env!("CARGO_BIN_EXE_backend-checker"))
        .current_dir(&project.0)
        .spawn()
        .unwrap();
    while !project.is_running("") {
        assert!(check.try_wait().unwrap().is_none());
        std::thread::sleep(Duration::from_millis(20));
    }
    (project, check)
}

#[test]
fn stops_the_app_if_the_check_is_killed() {
    let (project, mut check) = start_hanging("killed");
    check.kill().unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert!(!project.is_running(""));
}

#[test]
#[cfg(unix)]
fn stops_the_app_on_ctrl_c() {
    let (project, mut check) = start_hanging("ctrl-c");
    // Only to the check, as if from a terminal. The app is in another process group.
    let id = check.id().to_string();
    let kill = Command::new("kill").args(["-INT", &id]).status();
    assert!(kill.unwrap().success());
    let status = check.wait().unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert!(!project.is_running(""));
    assert_eq!(status.code(), Some(130));
}

/// A check adds to these variables itself.
#[test]
fn fills_the_port_into_options_for_java() {
    let project = Project::new("options", HEALTH, &item_routes(200));
    let settings = fs::read_to_string(project.0.join("backend-checker.toml")).unwrap();
    let print = match cfg!(windows) {
        true => "set > env.txt &",
        false => "env > env.txt;",
    };
    let settings = settings.replace("start = '", &format!("start = '{print} "));
    let options = "env = { JAVA_TOOL_OPTIONS = \"-Dserver.port={port}\",";
    project.write(
        "backend-checker.toml",
        &settings.replace("env = {", options),
    );
    assert!(project.check().status.success());
    let read = |file: &str| fs::read_to_string(project.0.join(file)).unwrap();
    let filled = format!("JAVA_TOOL_OPTIONS=-Dserver.port={} ", read("port.txt"));
    assert!(read("env.txt").contains(&filled));
}

#[test]
fn needs_no_ready_path_but_a_request() {
    let project = Project::new("short", "", &item_routes(200));
    let output = project.run(&["--config", "other.toml"]);
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(text.contains("`backend-checker init` writes one"), "{text}");

    let file = project.0.join("backend-checker.toml");
    let settings = fs::read_to_string(file).unwrap();
    let settings = settings.replace("ready = \"/health\"\n", "");
    project.write("backend-checker.toml", &settings);
    for args in [&[][..], &["find", "HEAD"]] {
        let output = project.run(args);
        let text = String::from_utf8(output.stderr).unwrap();
        assert!(text.contains("has no requests yet"), "{text}");
    }

    project.write("backend-checker.toml", &(settings + ITEMS));
    let output = project.check();
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(text, "0 of 1 requests changed\n");
}

#[test]
fn runs_after_a_check_that_was_stopped() {
    let project = Project::new("stopped", HEALTH, &item_routes(200));
    assert!(project.check().status.success());
    project.write(".git/backend-checker/index.lock", "");
    project.write(".git/backend-checker/a/.git/index.lock", "");
    let output = project.check();
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{text}");
}

#[test]
fn checks_out_the_line_endings_of_the_project() {
    let project = Project::new("line-endings", HEALTH, &item_routes(200));
    for (setting, text) in [("true", "one\r\ntwo\r\n"), ("false", "one\ntwo\n")] {
        project.git(&format!("config core.autocrlf {setting}"));
        project.write("page.txt", text);
        project.commit(setting);
        assert!(project.check().status.success());
        let copy = project.0.join(".git/backend-checker/a/page.txt");
        assert_eq!(fs::read_to_string(copy).unwrap(), text);
    }
}

#[test]
fn makes_a_damaged_copy_again() {
    let settings = format!("share = [\"packages\"]\n{HEALTH}");
    let project = Project::new("damaged", &settings, &item_routes(200));
    fs::create_dir(project.0.join("packages")).unwrap();
    project.write("packages/one.txt", "1");
    assert!(project.check().status.success());
    let copy = project.0.join(".git/backend-checker/a");
    fs::remove_dir_all(copy.join(".git/refs")).unwrap();
    let output = project.check();
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{text}");
    // The copy has a link to it.
    assert!(project.0.join("packages/one.txt").exists());
}

/// The health check and a list that answers with `status`.
fn item_routes(status: u16) -> String {
    format!(r#"{{ "GET /health": {{ "status": 200 }}, "GET /items": {{ "status": {status} }} }}"#)
}
