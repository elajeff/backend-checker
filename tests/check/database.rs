use std::fs;
use std::thread;
use std::time::Duration;

use postgres::{Client, NoTls};

use crate::*;

/// Creates a database with an empty `notes` table and points the project at it.
pub fn add_database(project: &Project, name: &str) -> Client {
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
    let text = without_causes(printed(&output).as_bytes());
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
    let text = without_causes(printed(&output).as_bytes());
    assert!(text.contains("0.0: \"b\" -> \"1\""), "{text}");

    let copies = "SELECT 1 FROM pg_database WHERE datname LIKE 'bc_copies_%_backend_checker_%'";
    assert!(postgres.query(copies, &[]).unwrap().is_empty());
}

/// The structure, every row and where the sequences are.
fn content(database: &mut Client) -> String {
    let content = "SELECT database_to_xml(true, false, '')::text || (SELECT json_agg(s) FROM pg_sequences s)::text";
    database.query_one(content, &[]).unwrap().get(0)
}

#[test]
#[ignore = "needs TEST_DATABASE_URL in Docker"]
fn only_reads_the_original() {
    let routes = r#"{
        "GET /health": { "status": 200 },
        "POST /notes": { "status": 201, "sql": ["INSERT INTO notes (title) VALUES ('b')"] },
        "DELETE /notes": { "status": 204, "sql": ["DELETE FROM notes"] }
    }"#;
    let requests = "[[request]]\nsend = \"POST /notes\"\n[[request]]\nsend = \"DELETE /notes\"\n";
    let project = Project::new("original", requests, routes);
    let mut postgres = add_database(&project, "bc_original");
    let server = std::env::var("TEST_DATABASE_URL").unwrap();
    let mut original = Client::connect(&format!("{server}/bc_original"), NoTls).unwrap();
    let setup = "CREATE ROLE bc_reader; GRANT SELECT ON notes TO bc_reader; \
                 INSERT INTO notes (title) VALUES ('a')";
    original.batch_execute(setup).unwrap();
    let before = content(&mut original);
    let settings = fs::read_to_string(project.0.join("backend-checker.toml")).unwrap();
    // The container reaches its own port under this name too, but it isn't a name of this machine.
    let (login, port) = server.rsplit_once('@').unwrap();
    let port = std::env::var("ONLINE_PORT").unwrap_or(port.rsplit(':').next().unwrap().into());
    let online = format!("{login}@host.docker.internal:{port}/bc_original");
    let online = format!("url = \"{online}\"\ncopy_to = \"{server}\"");
    let local = format!("url = \"{server}/bc_original\"");
    for settings in [&settings, &settings.replace(&local, &online)] {
        project.write("backend-checker.toml", settings);
        let output = project.check();
        let text = printed(&output);
        assert_eq!(text, "0 of 2 requests changed\n");
        assert_eq!(content(&mut original), before);
    }
    drop(original);
    let clean = "DROP DATABASE bc_original WITH (FORCE); DROP ROLE bc_reader";
    for command in clean.split("; ") {
        postgres.batch_execute(command).unwrap();
    }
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
    let text = printed(&output);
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
        let text = printed(&output);
        assert_eq!(text, "0 of 21 requests changed\n");
    }
}

/// The name can be written in the code, and only the port goes to the proxy.
#[test]
#[ignore = "needs TEST_DATABASE_URL"]
fn keeps_an_app_away_from_the_original_database() {
    let routes = r#"{ "GET /health": { "status": 200 } }"#;
    let project = Project::new("original-name", HEALTH, routes);
    add_database(&project, "bc_original_name");
    let settings = fs::read_to_string(project.0.join("backend-checker.toml")).unwrap();
    let settings = settings.replace("{db_name}", "bc_original_name?application_name={db_name}");
    project.write("backend-checker.toml", &settings);
    let output = project.check();
    let text = printed(&output);
    assert!(
        text.contains("this opens the original database bc_original_name"),
        "{text}"
    );
    assert_eq!(output.status.code(), Some(2));
}

/// Deleting one holds up the versions that are still running.
#[test]
#[ignore = "needs TEST_DATABASE_URL"]
fn keeps_every_copy_until_all_versions_are_done() {
    let routes = r#"{
        "GET /health": { "status": 200 },
        "GET /slow": { "status": 200 },
        "GET /copies": {
            "status": 200,
            "sql": ["SELECT count(*) FROM pg_database WHERE datname LIKE 'bc_until_end_%_again_%'"]
        }
    }"#;
    let requests = "[[request]]\nsend = \"GET /slow\"\n[[request]]\nsend = \"GET /copies\"\n";
    let project = Project::new("until_end", requests, routes);
    add_database(&project, "bc_until_end");
    let settings = fs::read_to_string(project.0.join("backend-checker.toml")).unwrap();
    // Both runs of the old version ask at the same time then.
    project.write(
        "backend-checker.toml",
        &format!("idle_seconds = 0\n{settings}"),
    );
    let slow = routes.replace("slow\": {", "slow\": { \"wait\": 2000,");
    project.write("routes.json", &slow);

    let output = project.check();
    let text = printed(&output);
    assert!(text.contains("0 of 2 requests changed"), "{text}");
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
    let text = without_causes(printed(&output).as_bytes());
    assert_eq!(
        text,
        "POST /notes\n  -1x BEGIN\n  -1x COMMIT\n\n1 of 1 requests changed\n"
    );
}

#[test]
#[ignore = "needs TEST_DATABASE_URL"]
fn counts_queries_that_come_after_the_answer() {
    let routes = r#"{
        "GET /health": { "status": 200 },
        "POST /notes": { "status": 201, "after": ["SELECT id FROM notes", "SELECT title FROM notes"] }
    }"#;
    let requests = "[[request]]\nsend = \"POST /notes\"\n[[request]]\nsend = \"GET /health\"\n";
    let project = Project::new("after", requests, routes);
    add_database(&project, "bc_after");
    let edited = routes.replace(", \"SELECT title FROM notes\"", "");
    project.write("routes.json", &edited);

    let output = project.check();
    let text = without_causes(printed(&output).as_bytes());
    // On a busy machine, the query can come after the next request has started. It can also be late
    // in every run, and then it's listed under `In the background`.
    let change = "\n  -1x SELECT title FROM notes\n\n";
    assert!(text.contains(change), "{text}");
}

#[test]
#[ignore = "needs TEST_DATABASE_URL"]
fn shows_a_removed_query_that_came_late_before() {
    let routes = r#"{
        "GET /health": { "status": 200 },
        "POST /notes": { "status": 201, "late": true, "after": ["SELECT title FROM notes"] }
    }"#;
    let requests = "[[request]]\nsend = \"POST /notes\"\n[[request]]\nsend = \"GET /health\"\n";
    let project = Project::new("removed", requests, routes);
    add_database(&project, "bc_removed");
    let edited = routes.replace(r#", "after": ["SELECT title FROM notes"]"#, "");
    project.write("routes.json", &edited);

    let output = project.check();
    let text = printed(&output);
    // On a busy computer it's late in both old runs sometimes, and then it's at the next request.
    assert!(text.contains("-1x SELECT title FROM notes"), "{text}");
}

#[test]
#[ignore = "needs TEST_DATABASE_URL"]
fn waits_for_queries_after_the_last_answer() {
    let routes = r#"{
        "GET /health": { "status": 200 },
        "POST /notes": { "status": 201, "late": true, "after": ["SELECT title FROM notes"] }
    }"#;
    let project = Project::new("last", "[[request]]\nsend = \"POST /notes\"\n", routes);
    add_database(&project, "bc_last");
    let edited = routes.replace(r#", "after": ["SELECT title FROM notes"]"#, "");
    project.write("routes.json", &edited);

    let output = project.check();
    let text = without_causes(printed(&output).as_bytes());
    assert_eq!(
        text,
        "POST /notes\n  -1x SELECT title FROM notes\n\n1 of 1 requests changed\n"
    );
}

#[test]
#[ignore = "needs TEST_DATABASE_URL"]
fn shows_a_removed_query_that_came_after_the_last_request() {
    let routes = r#"{
        "GET /health": { "status": 200 },
        "POST /notes": { "status": 201, "later": "INSERT INTO notes (title) VALUES ('a')" }
    }"#;
    let project = Project::new("later", "[[request]]\nsend = \"POST /notes\"\n", routes);
    add_database(&project, "bc_later");
    // Without the wait before the first request, all three runs are done at the same time.
    let settings = fs::read_to_string(project.0.join("backend-checker.toml")).unwrap();
    let settings = format!("idle_seconds = 0\n{settings}");
    project.write("backend-checker.toml", &settings);
    let later = r#", "later": "INSERT INTO notes (title) VALUES ('a')""#;
    project.write("routes.json", &routes.replace(later, ""));

    let output = project.check();
    let text = without_causes(printed(&output).as_bytes());
    assert_eq!(
        text,
        "In the background\n  -1x INSERT INTO notes (title) VALUES (?)\n\n0 of 1 requests changed\n"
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
    let text = printed(&output);
    assert_eq!(text, "0 of 20 requests changed\n");
    assert_eq!(output.status.code(), Some(0));
}

#[test]
#[ignore = "needs TEST_DATABASE_URL"]
fn watches_longer_if_something_changed() {
    let routes = r#"{
        "background": "DELETE FROM notes WHERE title = 'old'",
        "background_wait": 2000,
        "GET /health": { "status": 200 },
        "GET /notes": { "status": 200, "wait": 1800 }
    }"#;
    let requests = "[[request]]\nsend = \"GET /notes\"\n";
    let project = Project::new("slow-job", requests, routes);
    add_database(&project, "bc_slow_job");
    // Too fast now for the job to run during the request.
    project.write("routes.json", &routes.replace(r#", "wait": 1800"#, ""));

    let output = project.check();
    let text = printed(&output);
    assert_eq!(text, "0 of 1 requests changed\n");
}
