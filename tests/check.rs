use std::fs;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A folder with a settings file and the test app's routes.
struct Project(PathBuf);

impl Project {
    fn new(name: &str, requests: &str, routes: &str) -> Self {
        let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        let settings = format!(
            "[app]\nstart = '\"{}\"'\nready = \"/health\"\nready_seconds = 3\nenv = {{ PORT = \"{{port}}\" }}\n{requests}",
            test_app().display()
        );
        fs::write(folder.join("backend-checker.toml"), settings).unwrap();
        fs::write(folder.join("routes.json"), routes).unwrap();
        Self(folder)
    }

    fn check(&self) -> Output {
        Command::new(env!("CARGO_BIN_EXE_backend-checker"))
            .current_dir(&self.0)
            .output()
            .unwrap()
    }
}

/// `cargo test` builds the examples into a folder next to the command.
fn test_app() -> PathBuf {
    let command = Path::new(env!("CARGO_BIN_EXE_backend-checker"));
    let name = format!("test_app{}", std::env::consts::EXE_SUFFIX);
    command.with_file_name("examples").join(name)
}

#[test]
fn starts_the_app_and_stops_it_again() {
    let project = Project::new("starts", "", r#"{ "GET /health": { "status": 200 } }"#);
    let output = project.check();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(output.status.success(), "{text}");
    let address = text
        .strip_prefix("http://")
        .unwrap()
        .split(' ')
        .next()
        .unwrap();
    assert!(TcpStream::connect(address).is_err(), "still running");
}

#[test]
fn shows_the_output_of_an_app_that_stops_early() {
    let project = Project::new("stops-early", "", "not json");
    let output = project.check();
    let text = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(text.contains("the app stopped early"), "{text}");
    assert!(text.contains("panicked"), "{text}");
}

#[test]
fn signs_in_and_reuses_what_the_answers_gave() {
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
        r#"{
            "GET /health": { "status": 200 },
            "POST /login": {
                "status": 200, "needs": "name=ria%20%26%20co", "cookie": "session=s1; HttpOnly",
                "body": { "user": { "token": "abc" }, "items": [{ "id": 7 }] }
            },
            "DELETE /items/7": { "status": 204, "needs": "{\"reason\":\"old\"}" },
            "GET /me": { "status": 200, "needs": "session=s1" },
            "GET /items": { "status": 200, "needs": "Token abc" },
            "GET /crash": { "status": 0 }
        }"#,
    );
    let output = project.check();
    let text = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
    let lines: Vec<_> = text.lines().skip(1).collect();
    assert_eq!(
        lines,
        [
            "200 POST /login as ria-signing-in",
            "204 DELETE /items/{first} as ria",
            "204 DELETE /items/{first} as ria",
            "200 GET /me as ria-signing-in",
            "200 GET /items as ria",
            "no answer GET /crash",
        ]
    );
}
