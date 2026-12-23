use std::process::Command;

use crate::*;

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
