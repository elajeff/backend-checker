use std::fs;

use crate::automatic::{auto, auto_check};
use crate::*;

pub fn python() -> &'static str {
    if cfg!(windows) { "python" } else { "python3" }
}

/// A server with a list of notes in Python, answering `GET /notes/1` for the only request.
fn python_project(name: &str, notes: &str) -> Project {
    let requests = "[[request]]\nsend = \"GET /notes/1\"\n";
    let project = Project::new(name, requests, "{}");
    let settings = fs::read_to_string(project.0.join("backend-checker.toml")).unwrap();
    let start = settings
        .lines()
        .find(|line| line.starts_with("start"))
        .unwrap();
    let command = format!("start = '{} app.py'", python());
    let settings = settings.replace(start, &command);
    project.write("backend-checker.toml", &settings);
    project.write(
        "app.py",
        "\
import os
from http.server import BaseHTTPRequestHandler, HTTPServer

import notes


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200 if self.path == '/health' or notes.find(self.path[7:]) else 404)
        self.end_headers()


HTTPServer(('127.0.0.1', int(os.environ['PORT'])), Handler).serve_forever()
",
    );
    project.write("notes.py", notes);
    project.write(".git/info/exclude", "__pycache__");
    project.git("add .");
    project.git("-c user.name=test -c user.email=test@example.com commit --quiet -m python");
    project
}

/// Every edit has a part that `GET /notes/1` doesn't run.
#[test]
#[ignore = "needs Python 3.12"]
fn lists_edited_python_lines_that_no_request_ran() {
    let notes = "\
def find(id):
    if id == '3':
        print('three')
    if id == '4':
        print('''
        four''')
    return id

def drop(id):
    return None
";
    let project = python_project("python", notes);
    project.write(
        "notes.py",
        &notes
            .replace(
                "    if id == '3':\n        print('three')\n",
                "    # Only in January\n    if id == '2':\n        id = 'two'\n        print(id)\n",
            )
            .replace("four", "vier")
            .replace("drop(id)", "drop(id, now=False)"),
    );
    let output = project.check();
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        text,
        "0 of 1 requests changed\n\nNo request ran these edited lines:\n  notes.py:4-5: id = 'two'\n  notes.py:8: vier''')\n  notes.py:11: def drop(id, now=False):\n"
    );

    // Only the removed lines can tell that this edit wasn't tried.
    project.write("notes.py", "def find(id):\n    return id\n");
    let output = project.check();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.ends_with(
            "  notes.py:3 (removed): print('three')\n  notes.py:5-6 (removed): print('''\n  notes.py:9-10 (removed): def drop(id):\n"
        ),
        "{text}"
    );
}

/// `notes.ts` is built into one long line with a source map, like tsx does it. Every edit has a part that
/// `GET /notes/1` doesn't run.
#[test]
#[ignore = "needs Node"]
fn lists_edited_node_lines_that_no_request_ran() {
    let requests = "[[request]]\nsend = \"GET /notes/1\"\n";
    let project = Project::new("node", requests, "{}");
    let settings = fs::read_to_string(project.0.join("backend-checker.toml")).unwrap();
    let start = settings
        .lines()
        .find(|line| line.starts_with("start"))
        .unwrap();
    let settings = settings.replace(start, "build = 'node build.js'\nstart = 'node app.js'");
    project.write("backend-checker.toml", &settings);
    project.write(".gitignore", "built.js*");
    project.write(
        "build.js",
        "\
const fs = require('fs');
const lines = fs.readFileSync('notes.ts', 'utf8').split('\\n');
const digits = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
const encode = (value) => {
  let [rest, text] = [value < 0 ? -value * 2 + 1 : value * 2, ''];
  for (; rest > 31; rest >>= 5) text += digits[(rest & 31) + 32];
  return text + digits[rest];
};
let [built, mappings, last] = ['', [], [0, 0, 0, 0]];
lines.forEach((line, index) => {
  if (!line.trim() || line.includes('//')) return;
  const place = [built.length, 0, index, line.search(/\\S/)];
  mappings.push(place.map((value, i) => encode(value - last[i])).join(''));
  last = place;
  built += `${line.trim()} `;
});
fs.writeFileSync('built.js.map', JSON.stringify({ version: 3, sources: ['notes.ts'], mappings: mappings.join() }));
fs.writeFileSync('built.js', `${built}\\n//# sourceMappingURL=built.js.map`);
",
    );
    // Node only tells the first 1000 places in a script at once.
    let app = "unused();\n".repeat(1200);
    let app = format!("function unused() {{\n{app}}}\n")
        + "\
const { find } = require('./built.js');
require('http').createServer((request, response) => {
  if (request.url !== '/health') response.statusCode = find(request.url.slice(7));
  response.end();
}).listen(process.env.PORT, '127.0.0.1');
";
    let notes = "\
exports.find = (id) => {
  return save({
    id: id,
  });
};
function save(note) {
  if (note.id === '3') {
    return 404;
  }
  return 200;
}
";
    project.write("app.js", &app);
    project.write("notes.ts", notes);
    project.git("add .");
    project.git("-c user.name=test -c user.email=test@example.com commit --quiet -m node");
    project.write(
        "app.js",
        &app.replace(
            "  response.end",
            "  if (request.url === '/notes/2') response.statusCode = 500;\n  response.end",
        ),
    );
    project.write(
        "notes.ts",
        &notes.replace("id: id", "id: `${id}`").replace(
            "    return 404;",
            "    // Only in January\n    note.id = '4';\n    return 403;",
        ),
    );
    let output = project.check();
    let text = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
    assert_eq!(
        text,
        "0 of 1 requests changed\n\nNo request ran these edited lines:\n  app.js:1206 (part of it): if (request.url === '/notes/2') response.statusCode = 500;\n  notes.ts:9-10: note.id = '4';\n"
    );
}

/// Every edit has a part that `GET /notes/1` doesn't run.
#[test]
#[ignore = "needs Java 17"]
fn lists_edited_java_lines_that_no_request_ran() {
    let requests = "[[request]]\nsend = \"GET /notes/1\"\n";
    let project = Project::new("java", requests, "{}");
    let settings = fs::read_to_string(project.0.join("backend-checker.toml")).unwrap();
    let start = settings
        .lines()
        .find(|line| line.starts_with("start"))
        .unwrap();
    let settings = settings.replace(
        start,
        "build = 'javac -d classes src/app/*.java'\nstart = 'java -cp classes app.Main'",
    );
    project.write("backend-checker.toml", &settings);
    fs::create_dir_all(project.0.join("src/app")).unwrap();
    project.write(".gitignore", "classes");
    project.write(
        "src/app/Main.java",
        "\
package app;

import com.sun.net.httpserver.HttpServer;
import java.net.InetSocketAddress;

class Main {
    public static void main(String[] args) throws Exception {
        int port = Integer.parseInt(System.getenv(\"PORT\"));
        HttpServer server = HttpServer.create(new InetSocketAddress(\"127.0.0.1\", port), 0);
        server.createContext(\"/\", exchange -> {
            String path = exchange.getRequestURI().getPath();
            boolean found = path.equals(\"/health\") || Notes.find(path.substring(7)) != null;
            exchange.sendResponseHeaders(found ? 200 : 404, -1);
            exchange.close();
        });
        server.start();
    }
}
",
    );
    let notes = "\
package app;

class Notes {
    static String find(String id) {
        if (id.equals(\"3\"))
            System.out.println(\"three\");
        if (id.equals(\"4\"))
            System.out.println(
                \"four\");
        return id;
    }
}
";
    project.write("src/app/Notes.java", notes);
    project.git("add .");
    project.git("-c user.name=test -c user.email=test@example.com commit --quiet -m java");
    project.write(
        "src/app/Notes.java",
        &notes
            .replace(
                "        if (id.equals(\"3\"))\n            System.out.println(\"three\");\n",
                "        // Only in January\n        if (id.equals(\"2\")) {\n            id = \"two\";\n            System.out.println(id);\n        }\n",
            )
            .replace("four", "vier"),
    );
    let output = project.check();
    let text = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
    assert_eq!(
        text,
        "0 of 1 requests changed\n\nNo request ran these edited lines:\n  src/app/Notes.java:7-8: id = \"two\";\n  src/app/Notes.java:12: \"vier\");\n"
    );
}

#[test]
#[ignore = "needs Python 3.12"]
fn automatic_checks_ask_for_missing_requests() {
    let notes = "def find(id):\n    return id\n";
    let project = python_project("missing-requests", notes);
    auto(&project, "on");
    let edited = notes.replace(
        "def find(id):",
        "def find(id):\n    if id == '2':\n        return None",
    );
    project.write("notes.py", &edited);
    let (code, text) = auto_check(&project);
    assert_eq!(code, Some(2));
    assert!(text.contains("\n\n  notes.py:3: return None\n\n"), "{text}");

    // What the AI does with it.
    let settings = fs::read_to_string(project.0.join("backend-checker.toml")).unwrap();
    project.write(
        "backend-checker.toml",
        &(settings + "[[request]]\nsend = \"GET /notes/2\"\nstatus = 404\n"),
    );
    let command = text
        .lines()
        .find(|line| line.starts_with("  backend-checker "))
        .unwrap();
    let (_, old) = command.split_once("--against ").unwrap();
    let output = project.run(&["--against", old]);
    let text = without_causes(&output.stdout);
    assert_eq!(
        text,
        "GET /notes/2\n  status 200 -> 404\n\n1 of 2 requests changed\n"
    );
    assert_eq!(auto_check(&project), (Some(0), String::new()));
}
