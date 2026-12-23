use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use postgres::{Client, NoTls};

/// For tests that need any request.
const HEALTH: &str = "[[request]]\nsend = \"GET /health\"\n";

/// A Git repository with a settings file and the test app's routes, all committed.
struct Project(PathBuf);

impl Project {
    fn new(name: &str, requests: &str, routes: &str) -> Self {
        let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        let settings = format!(
            "idle_seconds = 1\n[app]\nstart = '\"{}\"'\nready = \"/health\"\nready_seconds = 3\nenv = {{ PORT = \"{{port}}\" }}\n{requests}",
            test_app().display()
        );
        fs::write(folder.join("backend-checker.toml"), settings).unwrap();
        fs::write(folder.join("routes.json"), routes).unwrap();
        let project = Self(folder);
        project.git("init --quiet");
        project.git("add .");
        project.git("-c user.name=test -c user.email=test@example.com commit --quiet -m first");
        project
    }

    fn git(&self, args: &str) {
        let mut git = Command::new("git");
        git.args(args.split(' ')).current_dir(&self.0);
        assert!(git.status().unwrap().success(), "git {args}");
    }

    fn write(&self, file: &str, text: &str) {
        fs::write(self.0.join(file), text).unwrap();
    }

    fn check(&self) -> Output {
        self.run(&[])
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_backend-checker"))
            .args(args)
            .current_dir(&self.0)
            .output()
            .unwrap()
    }
}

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
fn auto(project: &Project, args: &str) -> String {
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
fn auto_check(project: &Project) -> (Option<i32>, String) {
    let input = serde_json::json!({ "hook_event_name": "Stop", "cwd": project.0 });
    let output = run_hook(project, &["auto-check"], &input);
    let text = String::from_utf8(output.stderr).unwrap();
    (output.status.code(), text)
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

/// Runs `record`, sends the requests and returns the settings file and the output.
fn record(project: &Project, send: impl FnOnce(&str)) -> (String, String) {
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr();
    let port = port.unwrap().port();
    let mut recorder = Command::new(env!("CARGO_BIN_EXE_backend-checker"))
        .args(["record", &port.to_string()])
        .current_dir(&project.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(recorder.stdout.take().unwrap());
    let mut text = String::new();
    output.read_line(&mut text).unwrap();
    assert!(text.starts_with("Recording on"), "{text}");
    send(&format!("http://127.0.0.1:{port}"));
    recorder.stdin.take().unwrap().write_all(b"\n").unwrap();
    output.read_to_string(&mut text).unwrap();
    assert!(recorder.wait().unwrap().success(), "{text}");
    let settings = fs::read_to_string(project.0.join("backend-checker.toml")).unwrap();
    (settings, text)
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
    let text = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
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
        ]
    );
}

#[test]
fn compares_with_the_last_commit() {
    let request = "[[request]]\nsend = \"GET /items\"\n";
    let project = Project::new(
        "last-commit",
        request,
        r#"{ "GET /health": { "status": 200 }, "GET /items": { "status": 200 } }"#,
    );
    project.write(
        "routes.json",
        r#"{ "GET /health": { "status": 200 }, "GET /items": { "status": 500 } }"#,
    );
    let output = project.check();
    let text = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        text,
        "GET /items\n  status 200 -> 500\n\n1 of 1 requests changed\n"
    );

    for folder in ["", ".git/backend-checker/a"] {
        let port = fs::read_to_string(project.0.join(folder).join("port.txt")).unwrap();
        let connection = TcpStream::connect(format!("127.0.0.1:{port}"));
        assert!(connection.is_err(), "the app is still running");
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
    let text = String::from_utf8(project.check().stdout).unwrap();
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
    let request = "[[request]]\nsend = \"GET /items\"\n";
    let project = Project::new("slower", request, &item_routes(200));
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
fn stops_when_a_version_keeps_hanging() {
    let request = "[[request]]\nsend = \"GET /items\"\n";
    let requests = format!("answer_seconds = 1\n{request}repeat = 5\n");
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
fn finds_the_commit_behind_each_change() {
    let requests = "watch = [\"routes.json\"]\n[[request]]\nsend = \"GET /items\"\n[[request]]\nsend = \"GET /notes\"\n";
    let routes = |items: u16, notes: u16| {
        format!(
            r#"{{ "GET /health": {{ "status": 200 }}, "GET /items": {{ "status": {items} }}, "GET /notes": {{ "status": {notes} }} }}"#
        )
    };
    let project = Project::new("find", requests, &routes(200, 200));
    let commits = [
        ("items", routes(403, 200)),
        ("spaces", routes(403, 200) + " "),
        ("broken", "not json".into()),
        ("notes", routes(403, 404)),
        ("spaces-again", routes(403, 404) + " "),
    ];
    project.git("tag start");
    for (name, routes) in commits {
        project.write("routes.json", &routes);
        project.git(&format!(
            "-c user.name=test -c user.email=test@example.com commit --quiet -a -m {name}"
        ));
    }
    project.write("routes.json", &routes(500, 404));

    let output = project.run(&["find", "start"]);
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(1));
    // Without the short ids.
    let lines: Vec<_> = text
        .lines()
        .map(|line| match line.split_once(' ') {
            Some((id, title)) if id.len() >= 7 && id.chars().all(|c| c.is_ascii_hexdigit()) => {
                title
            }
            _ => line,
        })
        .collect();
    assert_eq!(
        lines.join("\n"),
        "\
items

GET /items
  status 200 -> 403

1 of 2 requests changed

One of these, since only the last one runs:
broken
notes

GET /notes
  status 200 -> 404

1 of 2 requests changed

edits that aren't committed

GET /items
  status 403 -> 500

1 of 2 requests changed
"
    );
}

#[test]
fn finds_new_commits_in_a_shallow_clone() {
    let project = Project::new("shallow", HEALTH, r#"{ "GET /health": { "status": 200 } }"#);
    // Git writes the commits a clone doesn't have the parents of into this file.
    let commit = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&project.0)
        .output();
    let commit = String::from_utf8(commit.unwrap().stdout).unwrap();
    project.write(".git/shallow", &commit);
    assert!(project.check().status.success());

    project.write("new.txt", "");
    project.git("add .");
    project.git("-c user.name=test -c user.email=test@example.com commit --quiet -m second");
    let output = project.check();
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{text}");
}

#[test]
fn shares_files_that_are_not_in_git() {
    let project = Project::new("shares", HEALTH, "{}");
    project.git("rm --quiet --cached routes.json");
    project.git("-c user.name=test -c user.email=test@example.com commit --quiet -m second");
    project.write("routes.json", r#"{ "GET /health": { "status": 200 } }"#);
    fs::create_dir(project.0.join("packages")).unwrap();
    project.write("packages/one.txt", "1");
    let settings = fs::read_to_string(project.0.join("backend-checker.toml")).unwrap();
    let share = "[app]\nshare = [\"routes.json\", \"packages\"]";
    project.write("backend-checker.toml", &settings.replace("[app]", share));

    // The second run finds the copy and the link from the first one.
    for _ in 0..2 {
        let output = project.check();
        let text = String::from_utf8(output.stderr).unwrap();
        assert!(output.status.success(), "{text}");
    }
    let old = project.0.join(".git/backend-checker/a");
    assert_eq!(
        fs::read_to_string(old.join("packages/one.txt")).unwrap(),
        "1"
    );
}

#[test]
#[ignore = "needs Node 18 and TEST_DATABASE_URL"]
fn writes_the_settings_of_a_node_app() {
    let project = Project::new("init", "", "{}");
    let mut postgres = add_database(&project, "bc_init");
    fs::remove_file(project.0.join("backend-checker.toml")).unwrap();
    let url = std::env::var("TEST_DATABASE_URL").unwrap() + "/bc_init";
    project.write(".env", &format!("DATABASE_URL=\"{url}?schema=public\"\n"));
    project.write(".gitignore", ".env\n");
    project.write(
        "package.json",
        r#"{ "scripts": { "build": "node build.js", "start": "node built.js" } }"#,
    );
    project.write(
        "build.js",
        "require('fs').copyFileSync('app.js', 'built.js')",
    );
    // Stops if it wouldn't use its own copy of the database.
    project.write(
        "app.js",
        r#"
        if (!process.env.DATABASE_URL.includes('bc_init_backend_checker')) process.exit(1);
        require('fs').accessSync('.env');
        require('http').createServer((request, answer) => {
            answer.statusCode = request.url === '/openapi.json' ? 200 : 404;
            answer.end('{"paths": {}}');
        }).listen(process.env.PORT);
        "#,
    );

    let output = project.run(&["init"]);
    let text = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
    assert!(output.status.success(), "{text}");
    let settings = fs::read_to_string(project.0.join("backend-checker.toml")).unwrap();
    let copy = url.rsplit_once('@').unwrap().0.to_string() + "@127.0.0.1:{db_port}/{db_name}";
    assert_eq!(
        settings,
        format!(
            r#"[app]
share = [".env"]
build = "npm run build"
start = "npm run start"
openapi = "/openapi.json"

[app.env]
DATABASE_URL = "{copy}?schema=public"
PORT = "{{port}}"

[database]
url = "{url}"
"#
        )
    );
    let copies = "SELECT 1 FROM pg_database WHERE datname LIKE 'bc_init_%'";
    assert!(postgres.query(copies, &[]).unwrap().is_empty());
}

#[test]
fn ignores_the_folder_a_version_runs_in() {
    let routes = r#"{
        "GET /health": { "status": 200 },
        "GET /items": { "status": 500, "body": "can't open {folder}/items.txt" }
    }"#;
    let request = "[[request]]\nsend = \"GET /items\"\n";
    let output = Project::new("folder", request, routes).check();
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(text, "0 of 1 requests changed\n");
}

#[test]
fn does_not_wait_for_what_a_build_leaves_running() {
    let build = match cfg!(windows) {
        true => "start /b ping -n 30 127.0.0.1",
        false => "sleep 30 &",
    };
    let settings = format!("build = \"{build}\"\n{HEALTH}");
    let project = Project::new("daemon", &settings, &item_routes(200));
    let started = Instant::now();
    assert!(project.check().status.success());
    assert!(started.elapsed() < Duration::from_secs(25));
}

#[test]
#[cfg(unix)]
fn stops_the_app_on_ctrl_c() {
    let routes = r#"{ "GET /health": { "status": 200 }, "GET /slow": { "hang": true } }"#;
    let request = "[[request]]\nsend = \"GET /slow\"\n";
    let project = Project::new("ctrl-c", request, routes);
    let mut check = Command::new(env!("CARGO_BIN_EXE_backend-checker"))
        .current_dir(&project.0)
        .spawn()
        .unwrap();
    let is_running = || {
        let port = fs::read_to_string(project.0.join("port.txt")).unwrap_or_default();
        TcpStream::connect(format!("127.0.0.1:{port}")).is_ok()
    };
    while !is_running() {
        assert!(check.try_wait().unwrap().is_none());
        thread::sleep(Duration::from_millis(20));
    }
    // Only to the check, as if from a terminal. The app is in another process group.
    let id = check.id().to_string();
    let kill = Command::new("kill").args(["-INT", &id]).status();
    assert!(kill.unwrap().success());
    let status = check.wait().unwrap();
    thread::sleep(Duration::from_millis(500));
    assert!(!is_running());
    assert_eq!(status.code(), Some(130));
}

#[test]
fn needs_no_ready_path_but_a_request() {
    let project = Project::new("short", "", &item_routes(200));
    let file = project.0.join("backend-checker.toml");
    let settings = fs::read_to_string(file).unwrap();
    let settings = settings.replace("ready = \"/health\"\n", "");
    project.write("backend-checker.toml", &settings);
    let output = project.check();
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(text.contains("has no requests yet"), "{text}");

    let request = "[[request]]\nsend = \"GET /items\"\n";
    project.write("backend-checker.toml", &(settings + request));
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

#[test]
fn records_requests() {
    let routes = r#"{
        "GET /health": { "status": 200 },
        "GET /notes?limit=2": { "status": 200, "body": [] },
        "POST /notes": { "status": 201, "needs": "\"title\":\"a\"", "body": { "id": 1 } }
    }"#;
    let project = Project::new("records", "", routes);
    let (settings, output) = record(&project, |url| {
        let list = format!("{url}/notes?limit=2");
        for _ in 0..2 {
            ureq::get(&list).call().unwrap();
        }
        let answer = ureq::post(format!("{url}/notes"))
            .header("content-type", "application/json")
            .header("x-team", "blue")
            .send(r#"{"title":"a"}"#);
        assert_eq!(answer.unwrap().status(), 201);
        ureq::get(&list).call().unwrap();
    });
    let recorded = r#"
[[request]]
send = "GET /notes?limit=2"

[[request]]
send = "POST /notes"
headers = { x-team = "blue" }
body = { title = "a" }

[[request]]
send = "GET /notes?limit=2"

"#;
    assert!(settings.ends_with(recorded), "{settings}\n{output}");
}

#[test]
fn records_logins_and_ids_that_change() {
    let routes = r#"{
        "GET /health": { "status": 200 },
        "POST /start": { "status": 200 },
        "POST /login": { "status": 200, "body": { "user": { "token": "abc-{port}" } } },
        "POST /notes": { "status": 201, "needs": "Bearer abc-{port}", "body": { "id": "n-{port}" } },
        "PUT /notes/n-{port}": { "status": 200, "needs": "\"copy\":\"n-{port}\"" },
        "POST /session": { "status": 200, "cookie": "session=s-{port}; HttpOnly" },
        "GET /me": { "status": 200, "needs": "session=s-{port}" }
    }"#;
    let existing = "[[request]]\nsend = \"POST /start\"\n";
    let project = Project::new("records-logins", existing, routes);
    let (settings, output) = record(&project, |url| {
        let app_port = fs::read_to_string(project.0.join("port.txt")).unwrap();
        let token = format!("Bearer abc-{app_port}");
        let send = |method: &str, path: &str, header: (&str, &str), body: &str| {
            let request = ureq::http::Request::builder()
                .method(method)
                .uri(format!("{url}{path}"))
                .header("content-type", "application/json")
                .header(header.0, header.1)
                .body(body.to_string());
            let answer = ureq::run(request.unwrap());
            assert!(answer.is_ok(), "{method} {path}");
        };
        send("POST", "/login", ("accept", "*/*"), r#"{"name":"ria"}"#);
        let header = ("authorization", token.as_str());
        send("POST", "/notes", header, r#"{"title":"a"}"#);
        let note = format!("/notes/n-{app_port}");
        send(
            "PUT",
            &note,
            header,
            &format!(r#"{{"copy":"n-{app_port}"}}"#),
        );
        send("POST", "/session", ("accept", "*/*"), "{}");
        let cookie = format!("other=1; session=s-{app_port}");
        send("GET", "/me", ("cookie", &cookie), "");
    });
    let recorded = r#"
[users.user1]
headers = { authorization = "Bearer {user_token}" }

[users.user2]
headers = {}

[[request]]
send = "POST /login"
body = { name = "ria" }
save = { user_token = "user.token" }

[[request]]
send = "POST /notes"
as = "user1"
body = { title = "a" }
save = { notes_id = "id" }

[[request]]
send = "PUT /notes/{notes_id}"
as = "user1"
body = { copy = "{notes_id}" }

[[request]]
send = "POST /session"
as = "user2"
body = {}

[[request]]
send = "GET /me"
as = "user2"

"#;
    assert!(settings.ends_with(recorded), "{settings}\n{output}");
    assert!(!output.contains("another status"), "{output}");
}

/// The health check and a list that answers with `status`.
fn item_routes(status: u16) -> String {
    format!(r#"{{ "GET /health": {{ "status": 200 }}, "GET /items": {{ "status": {status} }} }}"#)
}

#[test]
fn automatic_checks_report_every_edit_once() {
    let request = "[[request]]\nsend = \"GET /items\"\n";
    let project = Project::new("automatic", request, &item_routes(200));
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
    project.git("add .");
    project.git("-c user.name=test -c user.email=test@example.com commit --quiet -m second");
    let (code, text) = auto_check(&project);
    assert_eq!(code, Some(2));
    assert!(text.contains("GET /items\n  status 500 -> 404"), "{text}");

    project.write("backend-checker.toml", "not toml");
    assert_eq!(auto_check(&project).0, Some(2));
    assert_eq!(auto_check(&project), (Some(0), String::new()));
}

#[test]
fn automatic_checks_see_edits_committed_in_the_same_answer() {
    let request = "[[request]]\nsend = \"GET /items\"\n";
    let project = Project::new("committed", request, &item_routes(200));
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
    let request = "[[request]]\nsend = \"GET /items\"\n";
    let project = Project::new("formats", request, &item_routes(200));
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

    // Cursor may use the hook that's meant for Claude Code.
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
    for folder in [".claude", ".codex", ".gemini", ".cursor", ".copilot"] {
        fs::create_dir_all(home.join(folder)).unwrap();
    }
    fs::write(home.join(".claude/settings.json"), other).unwrap();
    let cursor = "{\n  \"version\": 1,\n  \"hooks\": {\n    \"stop\": [\n      {\n        \"command\": \"./audit.sh\"\n      }\n    ]\n  }\n}\n";
    fs::write(home.join(".cursor/hooks.json"), cursor).unwrap();
    let read = |file: &str| fs::read_to_string(home.join(file)).unwrap();
    let (on, off) = (
        "Automatic checks are on here, for Claude Code, Codex, Gemini CLI, Cursor, Copilot.\n",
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
    assert_eq!(auto(&project, "off --here"), off);
    assert_eq!(auto_check(&project).0, Some(0));
    assert_eq!(auto(&project, "on --here"), on);
    assert_eq!(auto_check(&project).0, Some(2));
    assert_eq!(auto(&project, "off"), off);
    assert_eq!(read(".claude/settings.json"), other);
    assert_eq!(read(".cursor/hooks.json"), cursor);
    assert!(!home.join(".codex/hooks.json").exists());
    assert!(!home.join(".copilot/hooks/backend-checker.json").exists());
}

/// Creates a database with an empty `notes` table and points the project at it.
fn python() -> &'static str {
    if cfg!(windows) { "python" } else { "python3" }
}

/// A server with a list of notes in Python, answering `GET /notes/1` for the only request.
fn python_project(name: &str, notes: &str) -> Project {
    let requests = "[[request]]\nsend = \"GET /notes/1\"\n";
    let project = Project::new(name, requests, "{}");
    let settings = fs::read_to_string(project.0.join("backend-checker.toml")).unwrap();
    let start = settings
        .lines()
        .find(|line| line.starts_with("start"))
        .unwrap();
    let command = format!("start = '{} app.py'", python());
    let settings = settings
        .replace(start, &command)
        .replace("ready_seconds = 3", "ready_seconds = 30");
    project.write("backend-checker.toml", &settings);
    project.write(
        "app.py",
        "\
import os
from http.server import BaseHTTPRequestHandler, HTTPServer

import notes


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200 if self.path == '/health' or notes.find(self.path[7:]) else 404)
        self.end_headers()


HTTPServer(('127.0.0.1', int(os.environ['PORT'])), Handler).serve_forever()
",
    );
    project.write("notes.py", notes);
    project.git("add .");
    project.git("-c user.name=test -c user.email=test@example.com commit --quiet -m python");
    project
}

/// Every edit has a part that `GET /notes/1` doesn't run.
#[test]
#[ignore = "needs Python 3.12"]
fn lists_edited_python_lines_that_no_request_ran() {
    let notes = "\
def find(id):
    if id == '3':
        print('three')
    if id == '4':
        print('''
        four''')
    return id

def drop(id):
    return None
";
    let project = python_project("python", notes);
    project.write(
        "notes.py",
        &notes
            .replace(
                "    if id == '3':\n        print('three')\n",
                "    # Only in January\n    if id == '2':\n        id = 'two'\n        print(id)\n",
            )
            .replace("four", "vier")
            .replace("drop(id)", "drop(id, now=False)"),
    );
    let output = project.check();
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        text,
        "0 of 1 requests changed\n\nNo request ran these edited lines:\n  notes.py:4-5: id = 'two'\n  notes.py:8: vier''')\n  notes.py:11: def drop(id, now=False):\n"
    );

    // Only the removed lines can tell that this edit wasn't tried.
    project.write("notes.py", "def find(id):\n    return id\n");
    let output = project.check();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.ends_with(
            "  notes.py:3 (removed): print('three')\n  notes.py:5-6 (removed): print('''\n  notes.py:9-10 (removed): def drop(id):\n"
        ),
        "{text}"
    );
}

/// Every edit has a part that `GET /notes/1` doesn't run.
#[test]
#[ignore = "needs Java 17"]
fn lists_edited_java_lines_that_no_request_ran() {
    let requests = "[[request]]\nsend = \"GET /notes/1\"\n";
    let project = Project::new("java", requests, "{}");
    let settings = fs::read_to_string(project.0.join("backend-checker.toml")).unwrap();
    let start = settings
        .lines()
        .find(|line| line.starts_with("start"))
        .unwrap();
    let settings = settings
        .replace(
            start,
            "build = 'javac -d classes src/app/*.java'\nstart = 'java -cp classes app.Main'",
        )
        .replace("ready_seconds = 3", "ready_seconds = 30");
    project.write("backend-checker.toml", &settings);
    fs::create_dir_all(project.0.join("src/app")).unwrap();
    project.write(".gitignore", "classes");
    project.write(
        "src/app/Main.java",
        "\
package app;

import com.sun.net.httpserver.HttpServer;
import java.net.InetSocketAddress;

class Main {
    public static void main(String[] args) throws Exception {
        int port = Integer.parseInt(System.getenv(\"PORT\"));
        HttpServer server = HttpServer.create(new InetSocketAddress(\"127.0.0.1\", port), 0);
        server.createContext(\"/\", exchange -> {
            String path = exchange.getRequestURI().getPath();
            boolean found = path.equals(\"/health\") || Notes.find(path.substring(7)) != null;
            exchange.sendResponseHeaders(found ? 200 : 404, -1);
            exchange.close();
        });
        server.start();
    }
}
",
    );
    let notes = "\
package app;

class Notes {
    static String find(String id) {
        if (id.equals(\"3\"))
            System.out.println(\"three\");
        if (id.equals(\"4\"))
            System.out.println(
                \"four\");
        return id;
    }
}
";
    project.write("src/app/Notes.java", notes);
    project.git("add .");
    project.git("-c user.name=test -c user.email=test@example.com commit --quiet -m java");
    project.write(
        "src/app/Notes.java",
        &notes
            .replace(
                "        if (id.equals(\"3\"))\n            System.out.println(\"three\");\n",
                "        // Only in January\n        if (id.equals(\"2\")) {\n            id = \"two\";\n            System.out.println(id);\n        }\n",
            )
            .replace("four", "vier"),
    );
    let output = project.check();
    let text = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
    assert_eq!(
        text,
        "0 of 1 requests changed\n\nNo request ran these edited lines:\n  src/app/Notes.java:7-8: id = \"two\";\n  src/app/Notes.java:12: \"vier\");\n"
    );
}

#[test]
#[ignore = "needs Python 3.12"]
fn automatic_checks_ask_for_missing_requests() {
    let notes = "def find(id):\n    return id\n";
    let project = python_project("missing-requests", notes);
    auto(&project, "on");
    let edited = notes.replace(
        "def find(id):",
        "def find(id):\n    if id == '2':\n        return None",
    );
    project.write("notes.py", &edited);
    let (code, text) = auto_check(&project);
    assert_eq!(code, Some(2));
    assert!(text.contains("\n\n  notes.py:3: return None\n\n"), "{text}");

    // What the AI does with it.
    let settings = fs::read_to_string(project.0.join("backend-checker.toml")).unwrap();
    project.write(
        "backend-checker.toml",
        &(settings + "[[request]]\nsend = \"GET /notes/2\"\n"),
    );
    let command = text
        .lines()
        .find(|line| line.starts_with("  backend-checker "))
        .unwrap();
    let (_, old) = command.split_once("--against ").unwrap();
    let output = project.run(&["--against", old]);
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        text,
        "GET /notes/2\n  status 200 -> 404\n\n1 of 2 requests changed\n"
    );
    assert_eq!(auto_check(&project), (Some(0), String::new()));
}

fn add_database(project: &Project, name: &str) -> Client {
    let server = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL is not set");
    let mut postgres = Client::connect(&format!("{server}/postgres"), NoTls).unwrap();
    let drop = format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)");
    postgres.batch_execute(&drop).unwrap();
    postgres
        .batch_execute(&format!("CREATE DATABASE {name}"))
        .unwrap();
    let mut database = Client::connect(&format!("{server}/{name}"), NoTls).unwrap();
    let table = "CREATE TABLE notes (id serial PRIMARY KEY, title text NOT NULL)";
    database.batch_execute(table).unwrap();

    let settings = fs::read_to_string(project.0.join("backend-checker.toml")).unwrap();
    let port = server.rsplit(':').next().unwrap();
    let url = format!("{server}/{{db_name}}").replace(port, "{db_port}");
    let env = format!("env = {{ DATABASE_URL = \"{url}\", ");
    let settings = settings.replace("env = {", &env);
    project.write(
        "backend-checker.toml",
        &format!("{settings}\n[database]\nurl = \"{server}/{name}\"\n"),
    );
    postgres
}

#[test]
#[ignore = "needs TEST_DATABASE_URL"]
fn gives_each_version_its_own_copy_of_the_database() {
    let routes = r#"{
        "GET /health": { "status": 200 },
        "POST /notes": { "status": 201, "sql": ["INSERT INTO notes (title) VALUES ('a')"] },
        "GET /notes": { "status": 200, "sql": ["SELECT title FROM notes"] }
    }"#;
    let requests =
        "[[request]]\nsend = \"POST /notes\"\nrepeat = 2\n\n[[request]]\nsend = \"GET /notes\"\n";
    let project = Project::new("copies", requests, routes);
    // Postgres cuts names off at 63 bytes.
    let name = "bc_copies_of_a_database_with_a_name_that_is_nearly_too_long";
    let mut postgres = add_database(&project, name);
    project.write(
        "routes.json",
        &routes.replace("SELECT title FROM notes", "SELECT id FROM notes"),
    );

    let output = project.check();
    let text = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
    // Both versions got the ids 1 and 2, so only the changed query shows up.
    assert_eq!(
        text,
        "GET /notes
  0.0: \"a\" -> \"1\"
  1.0: \"a\" -> \"2\"
  2 statements changed

1 of 3 requests changed

Add --full to see every change.
"
    );

    // Such as a dev server that's running.
    let server = std::env::var("TEST_DATABASE_URL").unwrap();
    let mut connected = Client::connect(&format!("{server}/{name}"), NoTls).unwrap();
    let add = "INSERT INTO notes (title) VALUES ('b')";
    connected.batch_execute(add).unwrap();
    let output = project.check();
    let text = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
    assert!(text.contains("0.0: \"b\" -> \"1\""), "{text}");

    let copies = "SELECT 1 FROM pg_database WHERE datname LIKE 'bc_copies_%_backend_checker_%'";
    assert!(postgres.query(copies, &[]).unwrap().is_empty());
}

#[test]
#[ignore = "needs TEST_DATABASE_URL"]
fn copies_the_database_before_a_dev_server_is_back() {
    let routes = r#"{
        "GET /health": { "status": 200 },
        "GET /notes": { "status": 200, "sql": ["SELECT id FROM notes"] }
    }"#;
    let wait = match cfg!(windows) {
        true => "echo 1 > building.txt & ping -n 4 127.0.0.1 > nul",
        false => "echo 1 > building.txt; sleep 3",
    };
    let settings = format!("build = '{wait}'\n[[request]]\nsend = \"GET /notes\"\n");
    let project = Project::new("restart", &settings, routes);
    add_database(&project, "bc_restart");
    let output = thread::scope(|scope| {
        let check = scope.spawn(|| project.check());
        while !project.0.join("building.txt").exists() {
            assert!(!check.is_finished());
            thread::sleep(Duration::from_millis(20));
        }
        let server = std::env::var("TEST_DATABASE_URL").unwrap();
        let mut dev_server = Client::connect(&format!("{server}/bc_restart"), NoTls).unwrap();
        let add = "INSERT INTO notes (title) VALUES ('a')";
        dev_server.batch_execute(add).unwrap();
        check.join().unwrap()
    });
    let text = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
    assert_eq!(text, "0 of 1 requests changed\n");
}

#[test]
#[ignore = "needs TEST_DATABASE_URL"]
fn checks_two_folders_with_the_same_database() {
    let routes = r#"{
        "GET /health": { "status": 200 },
        "POST /notes": { "status": 201, "sql": ["INSERT INTO notes (title) VALUES ('a')"] },
        "GET /notes": { "status": 200, "sql": ["SELECT id FROM notes"] }
    }"#;
    let requests =
        "[[request]]\nsend = \"POST /notes\"\nrepeat = 20\n\n[[request]]\nsend = \"GET /notes\"\n";
    let folders = ["one", "two"].map(|name| Project::new(name, requests, routes));
    for project in &folders {
        add_database(project, "bc_two_folders");
    }
    let outputs = thread::scope(|scope| {
        let checks = folders
            .each_ref()
            .map(|project| scope.spawn(|| project.check()));
        checks.map(|check| check.join().unwrap())
    });
    for output in outputs {
        let text = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
        assert_eq!(text, "0 of 21 requests changed\n");
    }
}

#[test]
#[ignore = "needs TEST_DATABASE_URL"]
fn shows_queries_that_changed_behind_the_same_answer() {
    let routes = r#"{
        "GET /health": { "status": 200 },
        "POST /notes": { "status": 201, "sql": ["BEGIN", "INSERT INTO notes (title) VALUES ('a')", "COMMIT"] }
    }"#;
    let requests = "[[request]]\nsend = \"POST /notes\"\n";
    let project = Project::new("queries", requests, routes);
    add_database(&project, "bc_queries");
    let edited = routes
        .replace(r#""BEGIN", "#, "")
        .replace(r#", "COMMIT""#, "");
    project.write("routes.json", &edited);

    let output = project.check();
    let text = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
    assert_eq!(
        text,
        "POST /notes\n  -1x BEGIN\n  -1x COMMIT\n\n1 of 1 requests changed\n"
    );
}

#[test]
#[ignore = "needs TEST_DATABASE_URL"]
fn finds_no_changes_in_unchanged_code() {
    let routes = r#"{
        "background": "DELETE FROM notes WHERE title = 'old'",
        "GET /health": { "status": 200 },
        "GET /notes": { "status": 200, "sql": ["SELECT 'same', random()"] }
    }"#;
    let requests = "[[request]]\nsend = \"GET /notes\"\nrepeat = 20\n";
    let project = Project::new("noise", requests, routes);
    add_database(&project, "bc_noise");

    let output = project.check();
    let text = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
    assert_eq!(text, "0 of 20 requests changed\n");
    assert_eq!(output.status.code(), Some(0));
}
