use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;

use crate::lines::python;
use crate::*;

/// Keeps the price in its cache, and counts visits in another numbered database.
const APP: &str = "\
import os, socket
from http.server import BaseHTTPRequestHandler, HTTPServer

def ask(*commands):
    with socket.create_connection(('127.0.0.1', int(os.environ['REDIS_PORT']))) as redis:
        redis.sendall(''.join(command + '\\r\\n' for command in commands).encode())
        answers = redis.makefile(newline='\\r\\n')
        return [answers.readline().strip() for _ in commands][-1]

class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        text = '{}'
        if self.path == '/price':
            if ask('EXISTS price') == ':0':
                ask('SET price 100')
            text = '{\"price\": %s}' % ask('STRLEN price')[1:]
        if self.path == '/visits':
            text = '{\"visits\": %s}' % ask('SELECT 1', 'INCR visits')[1:]
        if self.path == '/empty':
            ask('FLUSHALL')
        self.send_response(200)
        self.end_headers()
        self.wfile.write(text.encode())

HTTPServer(('127.0.0.1', int(os.environ['PORT'])), Handler).serve_forever()
";

/// Sends one command to the project's own Redis.
fn ask(command: &str) -> String {
    let url = std::env::var("TEST_REDIS_URL").expect("TEST_REDIS_URL is not set");
    let mut redis = TcpStream::connect(url.strip_prefix("redis://").unwrap()).unwrap();
    write!(redis, "{command}\r\n").unwrap();
    let mut answer = String::new();
    BufReader::new(redis).read_line(&mut answer).unwrap();
    answer.trim_end().into()
}

#[test]
#[ignore = "needs TEST_REDIS_URL and Python"]
fn gives_each_version_its_own_redis() {
    let url = std::env::var("TEST_REDIS_URL").expect("TEST_REDIS_URL is not set");
    let requests = format!(
        "\
[redis]
url = '{url}'

[[request]]
send = 'GET /price'

[[request]]
send = 'GET /visits'

[[request]]
send = 'GET /empty'
"
    );
    let project = Project::new("redis", &requests, "{}");
    let settings = fs::read_to_string(project.0.join("backend-checker.toml")).unwrap();
    let settings = settings.replace("env = {", "env = { REDIS_PORT = \"{redis_port}\",");
    project.write("backend-checker.toml", &settings);
    project.start_with(&format!("start = '{} app.py'", python()));
    project.write("app.py", APP);
    project.commit("app");
    ask("SET price 5");

    let text = printed(&project.check());
    assert!(text.contains("0 of 3 requests changed"), "{text}");
    project.write("app.py", &APP.replace("price 100", "price 99999"));
    let text = printed(&project.check());
    assert!(text.contains("price: 3 -> 5"), "{text}");
    assert!(text.contains("1 of 3 requests changed"), "{text}");
    // What the project itself has in there stays.
    assert_eq!(ask("STRLEN price"), ":1");

    let port = url.rsplit(':').next().unwrap();
    project.write("app.py", &APP.replace("os.environ['REDIS_PORT']", port));
    project.commit("fixed-port");
    // The visits can differ now, since the versions count together.
    let text = printed(&project.check());
    assert!(
        text.contains("The app never connected to the Redis"),
        "{text}"
    );
}
