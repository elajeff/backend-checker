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

/// Keeps a login for an hour and puts an email in a queue. The answer is always the same.
const WRITES: &str = "\
const net = require('net');
const http = require('http');
http.createServer((request, answer) => {
  const redis = net.connect(process.env.REDIS_PORT, '127.0.0.1');
  const id = require('crypto').randomUUID();
  const email = JSON.stringify({ to: 'ria', at: Date.now() });
  const send = (parts) => redis.write(`*${parts.length}\\r\\n` + parts.map((part) => `$${part.length}\\r\\n${part}\\r\\n`).join(''));
  if (request.url === '/login') {
    send(['SET', `login:${id}`, 'ria', 'EX', '3600']);
    send(['EVAL', \"return redis.call('HSET', KEYS[1], 'name', 'welcome', 'data', ARGV[1], 'opts', '{}')\", '1', 'bull:emails:1', email]);
  } else send(['PING']);
  let answers = request.url === '/login' ? 2 : 1;
  redis.on('data', (data) => {
    answers -= data.toString().split('\\r\\n').length - 1;
    if (answers === 0) redis.end(() => answer.end('{}'));
  });
}).listen(process.env.PORT);
";

#[test]
#[ignore = "needs TEST_REDIS_URL and Node"]
fn compares_what_is_written_to_redis() {
    let url = std::env::var("TEST_REDIS_URL").expect("TEST_REDIS_URL is not set");
    let requests = format!("[redis]\nurl = '{url}'\n\n[[request]]\nsend = 'POST /login'\n");
    let project = Project::new("redis-writes", &requests, "{}");
    let settings = fs::read_to_string(project.0.join("backend-checker.toml")).unwrap();
    let settings = settings.replace("env = {", "env = { REDIS_PORT = \"{redis_port}\",");
    project.write("backend-checker.toml", &settings);
    project.start_with("start = 'node app.js'");
    project.write("app.js", WRITES);
    project.commit("app");
    let text = printed(&project.check());
    assert!(text.contains("0 of 1 requests changed"), "{text}");

    let edited = WRITES
        .replace("3600", "60")
        .replace("to: 'ria'", "to: 'ola'");
    project.write("app.js", &edited);
    let text = printed(&project.run(&["--full"]));
    let expires = "options: \"EX 3600\" -> \"EX 60\" in Redis SET login:*";
    assert!(text.contains(expires), "{text}");
    let email = "data.to: \"ria\" -> \"ola\" in job emails/welcome";
    assert!(text.contains(email), "{text}");
}

#[test]
#[ignore = "needs TEST_REDIS_URL and Node"]
fn init_finds_redis_and_a_check_says_if_it_is_shared() {
    let url = std::env::var("TEST_REDIS_URL").expect("TEST_REDIS_URL is not set");
    let project = Project::new("init-redis", "", "{}");
    fs::remove_file(project.0.join("backend-checker.toml")).unwrap();
    project.write(".env", &format!("QUEUE_URL={url}/2\n"));
    project.write("package.json", r#"{ "main": "app.js" }"#);
    // Stops if it's the app's own Redis.
    project.write(
        "app.js",
        &format!(
            "\
const address = new URL(process.env.QUEUE_URL);
if (address.href === '{url}/2') process.exit(1);
require('net').connect(address.port, address.hostname);
require('http').createServer((request, answer) => answer.end('{{}}')).listen(process.env.PORT);
"
        ),
    );

    let output = project.run(&["init"]);
    assert!(output.status.success(), "{}", printed(&output));
    let settings = fs::read_to_string(project.0.join("backend-checker.toml")).unwrap();
    let variable = "QUEUE_URL = \"redis://127.0.0.1:{redis_port}/2\"\n";
    assert!(settings.contains(variable), "{settings}");
    let redis = format!(
        "\n[redis]\nurl = \"{}\"\n",
        url.replace("127.0.0.1", "localhost")
    );
    assert!(settings.ends_with(&redis), "{settings}");

    let shared = settings.replace(variable, "").replace(&redis, "") + "\n" + HEALTH;
    project.write("backend-checker.toml", &shared);
    project.write(
        "app.js",
        "require('http').createServer((_, answer) => answer.end()).listen(process.env.PORT);",
    );
    project.commit("shared");
    let output = project.check();
    let text = printed(&output);
    assert!(
        text.contains("Every version uses the app's own Redis"),
        "{text}"
    );
    assert!(text.contains(variable), "{text}");
    assert_eq!(output.status.code(), Some(2));
}
