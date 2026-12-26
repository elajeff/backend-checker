use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};

use crate::*;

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

#[test]
fn records_requests() {
    let routes = r#"{
        "GET /health": { "status": 200 },
        "GET /health?_rsc=1rlhu": { "status": 200 },
        "GET /notes?limit=2": { "status": 200, "body": [] },
        "GET /notes?limit=2&_rsc=1rlhu": { "status": 200, "body": [] },
        "GET /notes/7": { "status": 404 },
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
        // Next.js sends these when a link is clicked, when it only comes into view, and for a form.
        ureq::get(format!("{list}&_rsc=1rlhu")).call().unwrap();
        let early = ureq::get(format!("{url}/health?_rsc=1rlhu"));
        early.header("next-router-prefetch", "1").call().unwrap();
        let form = ureq::post(format!("{url}/health")).header("next-action", "7f23");
        form.send("[]").unwrap_err();
        ureq::get(format!("{url}/notes/7")).call().unwrap_err();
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

[[request]]
send = "GET /notes/7"
status = 404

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
