use crate::*;

#[test]
fn compares_what_comes_over_a_websocket() {
    let requests = r#"
[users]
ria = { headers = { x-user = "ria" } }
ola = { headers = { x-user = "ola" } }

[[request]]
send = "WS /chat"
as = "ria"

[[request]]
send = "WS /chat"
as = "ola"
messages = [{ type = "typing" }]

[[request]]
send = "POST /notes"
as = "ria"
body = { title = "a" }
"#;
    let routes = r#"{
        "GET /health": { "status": 200 },
        "GET /chat": { "socket": { "type": "welcome" }, "reply": { "type": "seen", "by": 1 } },
        "POST /notes": { "status": 201, "tell": { "type": "note", "title": "a" } }
    }"#;
    let project = Project::new("socket", requests, routes);
    let output = project.check();
    assert_eq!(printed(&output), "0 of 3 requests changed\n");

    let edited = routes.replace(r#""by": 1"#, r#""by": 2"#);
    project.write(
        "routes.json",
        &edited.replace(r#""title": "a""#, r#""title": "b""#),
    );
    let output = project.run(&["--full"]);
    assert_eq!(
        without_causes(&output.stdout),
        r#"WS /chat as ola
  by: 1 -> 2 in message "seen" on WS /chat as ola

POST /notes as ria
  title: "a" -> "b" in message "note" on WS /chat as ola
  title: "a" -> "b" in message "note" on WS /chat as ria

2 of 3 requests changed
"#
    );
}
