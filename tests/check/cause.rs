use crate::*;

const ROUTES: &str = r#"{
    "GET /health": { "status": 200 },
    "GET /items": { "status": 200 },
    "GET /a": { "status": 200 },
    "GET /b": { "status": 200 },
    "GET /c": { "status": 200 },
    "GET /notes": { "status": 200 },
    "GET /d": { "status": 200 },
    "GET /e": { "status": 200 },
    "GET /f": { "status": 200 },
    "GET /tags": { "status": 200 }
}"#;

fn edited(name: &str, edits: &[(&str, &str)]) -> Output {
    let requests = "[[request]]\nsend = \"GET /items\"\n[[request]]\nsend = \"GET /notes\"\n";
    let project = Project::new(name, requests, ROUTES);
    let mut routes = ROUTES.to_string();
    for (path, answer) in edits {
        let old = format!(r#""GET {path}": {{ "status": 200 }}"#);
        assert!(routes.contains(&old));
        routes = routes.replace(&old, &format!(r#""GET {path}": {answer}"#));
    }
    project.write("routes.json", &routes);
    project.check()
}

#[test]
fn names_the_edit_each_change_comes_from() {
    let output = edited(
        "cause",
        &[
            ("/items", r#"{ "status": 500 }"#),
            ("/notes", r#"{ "status": 404 }"#),
            ("/tags", r#"{ "status": 201 }"#),
        ],
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        r#"GET /items
  status 200 -> 500
  because of routes.json:3

GET /notes
  status 200 -> 404
  because of routes.json:7

2 of 2 requests changed

It doesn't happen without these edits:
  routes.json:3
    - "GET /items": { "status": 200 },
    + "GET /items": { "status": 500 },
  routes.json:7
    - "GET /notes": { "status": 200 },
    + "GET /notes": { "status": 404 },
"#
    );
}

#[test]
fn names_the_edit_that_stops_the_app_from_starting() {
    let edits = [("/items", r#"{ "status": 500 }"#), ("/notes", "nothing")];
    let output = edited("cause-start", &edits);
    let text = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(
        text.ends_with(
            r#"
It doesn't happen without these edits:
  routes.json:7
    - "GET /notes": { "status": 200 },
    + "GET /notes": nothing,
"#
        ),
        "{text}"
    );
}
