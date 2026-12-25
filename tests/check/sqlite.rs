use std::fs;
use std::process::Command;

use crate::lines::python;
use crate::*;

const REQUESTS: &str = "\
[database]
file = 'data/notes.db'

[[request]]
send = 'GET /add'

[[request]]
send = 'GET /add'
";

/// Every request adds a note and answers with all of them. The path of the database is in the code.
const APP: &str = "\
import json, os, sqlite3
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        notes = []
        if self.path == '/add':
            db = sqlite3.connect(Path(__file__).parent / 'data/notes.db')
            with db:
                db.execute('INSERT INTO notes VALUES (?)', ('new',))
            notes = db.execute('SELECT * FROM notes').fetchall()
            db.close()
        self.send_response(200)
        self.end_headers()
        self.wfile.write(json.dumps(notes).encode())

HTTPServer(('127.0.0.1', int(os.environ['PORT'])), Handler).serve_forever()
";

#[test]
#[ignore = "needs Python"]
fn gives_each_version_a_copy_of_an_sqlite_file() {
    let project = Project::new("sqlite", REQUESTS, "{}");
    fs::create_dir(project.0.join("data")).unwrap();
    project.write("app.py", APP);
    project.write(".gitignore", "data");
    let app = format!("'\"{}\"'", test_app().display());
    let settings = fs::read_to_string(project.0.join("backend-checker.toml")).unwrap();
    let start = format!("'{} app.py'", python());
    project.write("backend-checker.toml", &settings.replace(&app, &start));
    project.git("add .");
    project.git("-c user.name=test -c user.email=test@example.com commit --quiet -m app");
    // Its data is only in the -wal file, since the connection is never closed.
    let create = "import os, sqlite3; db = sqlite3.connect('data/notes.db'); \
                  db.execute('PRAGMA journal_mode = WAL'); db.execute('CREATE TABLE notes (text)'); \
                  db.execute('INSERT INTO notes VALUES (1)'); db.commit(); os._exit(0)";
    let mut create_data = Command::new(python());
    create_data.args(["-c", create]).current_dir(&project.0);
    assert!(create_data.status().unwrap().success());
    let before = fs::read(project.0.join("data/notes.db-wal")).unwrap();

    let output = project.check();
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(text, "0 of 2 requests changed\n");

    project.write("app.py", &APP.replace("'new'", "'newer'"));
    let output = project.run(&["--full"]);
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("1.0: \"new\" -> \"newer\""), "{text}");
    assert!(
        text.contains("value 1: new -> newer in INSERT INTO notes VALUES (?)"),
        "{text}"
    );
    let after = fs::read(project.0.join("data/notes.db-wal")).unwrap();
    assert!(before == after, "a check changed the project's own data");
}

#[test]
fn refuses_an_app_that_would_open_its_own_file() {
    let routes = r#"{ "GET /health": { "status": 200 } }"#;
    let database = format!("[database]\nfile = 'notes.db'\n\n{HEALTH}");
    let project = Project::new("sqlite-own-file", &database, routes);
    project.write("notes.db", "");
    let output = project.check();
    let text = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(
        text.contains("nothing tells the app to open the copy"),
        "{text}"
    );
}
