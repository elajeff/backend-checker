use std::process::Command;

use crate::lines::python;
use crate::*;

const APP: &str = "\
import json, os, pymysql
from http.server import BaseHTTPRequestHandler, HTTPServer

class Handler(BaseHTTPRequestHandler):
    def do(self):
        rows = []
        if self.path == '/notes':
            db = pymysql.connect(host='127.0.0.1', port=int(os.environ['DB_PORT']), user=os.environ['DB_USER'],
                password=os.environ['DB_PASSWORD'], database=os.environ['DB_NAME'],
                # mysql2 3.24 asks for query attributes too, even if the server doesn't offer them.
                client_flag=1 << 27)
            cursor = db.cursor()
            if self.command == 'POST':
                cursor.execute('INSERT INTO notes (title) VALUES (%s)', (\"it's\",))
                db.commit()
            else:
                cursor.execute('SELECT id, title FROM all_notes')
                rows = cursor.fetchall()
            db.close()
        self.send_response(200)
        self.end_headers()
        self.wfile.write(json.dumps(rows).encode())
    do_GET = do_POST = do

HTTPServer(('127.0.0.1', int(os.environ['PORT'])), Handler).serve_forever()
";

/// Runs the statements and prints the rows of the last one.
const ASK: &str = "\
import os, sys, pymysql
from urllib.parse import urlparse
url = urlparse(os.environ['TEST_MYSQL_URL'])
db = pymysql.connect(host=url.hostname, port=url.port, user=url.username, password=url.password, autocommit=True)
cursor = db.cursor()
for statement in sys.argv[1:]:
    cursor.execute(statement)
print(cursor.fetchall())
";

fn ask(statements: &[&str]) -> String {
    let output = Command::new(python())
        .args(["-c", ASK])
        .args(statements)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", printed(&output));
    String::from_utf8(output.stdout).unwrap().trim_end().into()
}

#[test]
#[ignore = "needs TEST_MYSQL_URL and Python with PyMySQL"]
fn compares_queries_on_copies_of_a_mysql_database() {
    let url = std::env::var("TEST_MYSQL_URL").expect("TEST_MYSQL_URL is not set");
    let login = url.strip_prefix("mysql://").unwrap();
    let (user, password) = login.split_once('@').unwrap().0.split_once(':').unwrap();
    ask(&[
        "DROP DATABASE IF EXISTS bc_notes",
        "CREATE DATABASE bc_notes",
        "USE bc_notes",
        "CREATE TABLE notes (id int AUTO_INCREMENT PRIMARY KEY, title text)",
        // A copy can be on a server that doesn't have the login of the one who made the view.
        "CREATE DEFINER = 'gone'@'%' VIEW all_notes AS SELECT * FROM notes",
    ]);
    let requests = format!(
        "[[request]]\nsend = \"POST /notes\"\nrepeat = 2\n\n[[request]]\nsend = \"GET /notes\"\n\n\
         [database]\nurl = \"{url}/bc_notes\"\n"
    );
    let project = Project::new("mysql", &requests, "{}");
    let settings = fs::read_to_string(project.0.join("backend-checker.toml")).unwrap();
    let env = format!(
        "env = {{ DB_PORT = \"{{db_port}}\", DB_NAME = \"{{db_name}}\", DB_USER = \"{user}\", \
         DB_PASSWORD = \"{password}\","
    );
    project.write("backend-checker.toml", &settings.replace("env = {", &env));
    project.start_with(&format!("start = '{} app.py'", python()));
    project.write("app.py", APP);
    project.commit("app");
    assert_eq!(printed(&project.check()), "0 of 3 requests changed\n");

    project.write(
        "app.py",
        &APP.replace("it's", "it's new")
            .replace("SELECT id, title", "SELECT title"),
    );
    let text = without_causes(&project.run(&["--full"]).stdout);
    for change in [
        "value 1: it's -> it's new in INSERT INTO notes (title) VALUES (?)",
        "-1x SELECT id, title FROM all_notes",
        "+1x SELECT title FROM all_notes",
        "3 of 3 requests changed",
    ] {
        assert!(text.contains(change), "{text}");
    }
    assert_eq!(ask(&["SELECT count(*) FROM bc_notes.notes"]), "((0,),)");
    let copies = "SHOW DATABASES LIKE 'bc_notes_backend_checker%'";
    assert_eq!(ask(&[copies]), "()");
}
