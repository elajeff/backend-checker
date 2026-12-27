use crate::automatic::{auto, auto_check};
use crate::database::add_database;
use crate::*;

const HASH: &str = "$2b$10$abcdefghijklmnopqrstuv";

fn users(password: &str) -> String {
    format!(
        r#"{{
        "GET /health": {{ "status": 200 }},
        "GET /users": {{ "status": 200, "body": {{ "users": [{{ "name": "Ria", {password} }}] }} }}
    }}"#
    )
}

#[test]
fn lists_a_password_in_an_answer_once() {
    let requests = "[[request]]\nsend = \"GET /users\"\n";
    let hash = format!(r#""secret": "{HASH}", "password_hint": "a pet""#);
    let project = Project::new("notes-password", requests, &users(&hash));
    let note = "  A password hash in the answer, at users[].secret\n    GET /users\n";
    assert!(printed(&project.check()).ends_with(note));
    let output = project.check();
    assert!(!printed(&output).contains("password"));
    assert_eq!(output.status.code(), Some(0));
    let output = printed(&project.run(&["--full"]));
    assert!(output.ends_with(note), "{output}");
    assert!(!output.contains(HASH), "{output}");

    auto(&project, "on");
    // Neither of these is one.
    project.write(
        "routes.json",
        &users(r#""password": "Is too short", "Password": "***""#),
    );
    assert!(!auto_check(&project).1.contains("in the answer, at"));
    project.write("routes.json", &users(r#""password": "tr0ub4dor""#));
    let (_, text) = auto_check(&project);
    let note = "  A password in the answer, at users[].password (new with this edit)\n";
    assert!(text.contains(note), "{text}");
}

#[test]
#[ignore = "needs TEST_DATABASE_URL"]
fn lists_a_query_that_runs_for_each_row() {
    let routes = |times: usize| {
        let queries: Vec<_> = (0..times)
            .map(|id| format!("\"SELECT title FROM notes WHERE id = {id}\""))
            .collect();
        format!(
            r#"{{ "GET /health": {{ "status": 200 }}, "GET /notes": {{ "status": 200, "sql": [{}] }} }}"#,
            queries.join(", ")
        )
    };
    let requests = "[[request]]\nsend = \"GET /notes\"\n";
    let project = Project::new("notes-query", requests, &routes(5));
    add_database(&project, "bc_notes_query");
    let text = printed(&project.check());
    let note = "  The same query 5 times for one request: SELECT ... FROM notes WHERE id = ?\n    GET /notes\n";
    assert!(text.ends_with(note), "{text}");

    project.write("routes.json", &routes(4));
    project.commit("fewer");
    assert!(!printed(&project.run(&["--full"])).contains("The same query"));
}
