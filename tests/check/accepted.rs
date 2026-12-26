use crate::*;

const ROUTES: &str = r#"{
    "GET /health": { "status": 200 },
    "GET /items": { "status": 200, "body": { "text": "TEXT-a" } },
    "GET /notes": { "status": 200 }
}"#;

#[test]
fn lists_an_accepted_change_only_if_it_changes_further() {
    let requests = "[[request]]\nsend = \"GET /items\"\n[[request]]\nsend = \"GET /notes\"\n";
    // The report only shows the start of it.
    let text = "long ".repeat(30);
    let routes = ROUTES.replace("TEXT", &text);
    let project = Project::new("accept", requests, &routes);
    let commit = || {
        project.git("add .");
        project.git("-c user.name=test -c user.email=test@example.com commit --quiet -m next");
    };
    let answers = |end: &str| routes.replace("-a", end);
    let check = || {
        let output = project.check();
        (output.status.code(), without_causes(&output.stdout))
    };

    project.write(
        "routes.json",
        &answers("-b").replace("notes\": { \"status\": 200", "notes\": { \"status\": 500"),
    );
    let (_, report) = check();
    assert!(report.contains("2 of 2 requests changed"), "{report}");
    let unknown = project.run(&["accept", "GET /tags"]);
    assert_eq!(unknown.status.code(), Some(2));
    let accept = project.run(&["accept", "GET /items", "--note", "new wording"]);
    assert_eq!(accept.status.code(), Some(0));
    let status = String::from_utf8(project.run(&["status"]).stdout).unwrap();
    let accepted = "accepted changes of these requests:\n  GET /items: new wording\n";
    assert!(status.ends_with(accepted), "{status}");
    let (_, report) = check();
    assert_eq!(
        report,
        "GET /notes\n  status 200 -> 500\n\n1 of 2 requests changed\n\nChanges that aren't listed because you accepted them: 1\n"
    );

    project.write("routes.json", &answers("-b"));
    assert_eq!(check().0, Some(0));
    project.write("routes.json", &answers("-c"));
    assert_eq!(check().0, Some(1));

    // Once it's committed, the same change is another one.
    project.write("routes.json", &answers("-b"));
    commit();
    project.write("routes.json", &answers("-a"));
    commit();
    project.write("routes.json", &answers("-b"));
    assert_eq!(check().0, Some(1));
    assert_eq!(project.run(&["accept", "--all"]).status.code(), Some(0));
    assert_eq!(check().0, Some(0));
}
