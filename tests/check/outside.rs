use crate::automatic::{auto, auto_check};
use crate::lines::python;
use crate::*;

/// Every request tries to pay and to send a message. Nobody can own a name that ends in `.example`.
const APP: &str = "\
const https = require('https');
const send = (url, headers, parts) => new Promise((done, failed) => {
  const call = https.request(url, { method: 'POST', headers }, (answer) => {
    let text = '';
    answer.on('data', (part) => { text += part; });
    answer.on('end', () => done(answer.statusCode + text));
  });
  call.on('error', failed);
  for (const part of parts) call.write(part);
  call.end();
});
const handle = async (request, response) => {
  if (request.url === '/health') return response.end();
  const body = new URLSearchParams({ amount: '100', card: 'c/1' });
  const paid = await fetch('https://pay.example/v1/payments/7', { method: 'POST', body });
  const sent = await send('https://chat.example/messages', { accept: 'application/json' }, ['paid ', '100']);
  response.end(`${paid.status} ${await paid.text()} ${sent}`);
};
require('http').createServer((request, response) => {
  handle(request, response).catch((error) => {
    response.statusCode = 500;
    response.end(String(error.cause || error));
  });
}).listen(process.env.PORT);
";

fn project(name: &str, start: &str, file: &str, app: &str) -> Project {
    let project = Project::new(name, "[[request]]\nsend = 'GET /pay'\n", "{}");
    project.start_with(&format!("start = '{start}'"));
    project.write(file, app);
    project.commit("app");
    project
}

#[test]
#[ignore = "needs Node"]
fn holds_calls_to_other_services_back_and_compares_them() {
    let project = project("outside-node", "node app.js", "app.js", APP);
    project.write(
        "app.js",
        &APP.replace("amount: '100'", "amount: '900'")
            .replace("${paid.status} ", "${paid.status}, "),
    );
    let output = project.run(&["--full"]);
    let text = without_causes(&output.stdout);
    let expected = "\
GET /pay
  answer: \"200 {} 200{}\" -> \"200, {} 200{}\"
  amount: \"100\" -> \"900\" in POST https://pay.example/v1/payments/*

1 of 1 requests changed

These calls to other services were held back:
  POST https://chat.example/messages
  POST https://pay.example/v1/payments/*
Each got an empty answer, as if it had worked. If the app needs a real one, add the host to `save_answers` to ask once and keep the answer, or to `let_through` to ask every time.
";
    assert!(text.starts_with(expected), "{text}");
}

/// Nodemailer logs in if the server takes a login, and fails if there's none in the settings. That's
/// normal with a mail server on the same computer.
#[test]
#[ignore = "needs Node"]
fn offers_node_no_login_for_emails() {
    let app = "\
const net = require('net');
require('http').createServer((request, response) => {
  if (request.url === '/health') return response.end();
  const client = net.connect(1025, 'localhost', () => client.write('EHLO app\\r\\n'));
  let text = '';
  client.on('data', (part) => {
    text += part;
    if (!text.includes('250 ')) return;
    response.statusCode = text.includes('AUTH') ? 500 : 200;
    client.end(() => response.end());
  });
}).listen(process.env.PORT);
";
    let project = project("outside-login", "node app.js", "app.js", app);
    let output = project.check();
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(text, "0 of 1 requests changed\n");
}

#[test]
#[ignore = "needs Node"]
fn names_the_calls_if_the_app_does_not_start() {
    let app =
        "fetch('https://login.example/token', { method: 'POST' }).then(() => process.exit(1))";
    let project = project("outside-start", "node app.js", "app.js", app);
    let output = project.check();
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(text.contains("the app stopped early"), "{text}");
    assert!(
        text.contains("\n  POST https://login.example/token\n"),
        "{text}"
    );
}

/// Nothing on the internet has this address, so a call that isn't held back gets no answer.
const PYTHON_APP: &str = "\
import asyncio, http.client, os, socket, ssl
from http.server import BaseHTTPRequestHandler, HTTPServer
try:
    from uvloop import run
except ImportError:
    from asyncio import run

def pay():
    connection = socket.create_connection(('203.0.113.7', 443))
    call = http.client.HTTPConnection('pay.example')
    call.sock = ssl.create_default_context().wrap_socket(connection, server_hostname='pay.example')
    call.request('POST', '/payments', '{\"amount\": 100}', {'Content-Type': 'application/json'})
    return call.getresponse().read()

async def send():
    reader, writer = await asyncio.open_connection(
        '203.0.113.7', 443, ssl=True, server_hostname='chat.example')
    writer.write(b'POST /messages HTTP/1.1\\r\\nHost: chat.example\\r\\nContent-Length: 4\\r\\n\\r\\npaid')
    return await reader.readline()

class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        answer = pay() + run(send()) if self.path == '/pay' else b''
        self.send_response(200)
        self.end_headers()
        self.wfile.write(answer)

HTTPServer(('127.0.0.1', int(os.environ['PORT'])), Handler).serve_forever()
";

#[test]
#[ignore = "needs Python"]
fn holds_calls_back_in_python() {
    let start = format!("{} app.py", python());
    let project = project("outside-python", &start, "app.py", PYTHON_APP);
    project.write("app.py", &PYTHON_APP.replace("pay() + run", "run"));
    let output = project.check();
    let text = without_causes(&output.stdout);
    let expected = "\
GET /pay
  answer: \"{}HTTP/1.1 200 \\r\\n\" -> \"HTTP/1.1 200 \\r\\n\"
  -1x POST https://pay.example/payments

1 of 1 requests changed

These calls to other services were held back:
  POST https://chat.example/messages
  POST https://pay.example/payments
";
    assert!(text.starts_with(expected), "{text}");
}

/// Django and most other Python code send their emails like this.
const MAIL_APP: &str = "\
import os, smtplib, uuid
from email.message import EmailMessage
from http.server import BaseHTTPRequestHandler, HTTPServer

def send(name):
    email = EmailMessage()
    email['From'], email['To'], email['Subject'] = 'app@app.example', 'ria@app.example', 'Willkommen, Zoë'
    email.set_content(f'Hi {name}\\n.\\nhttps://app.example/confirm?token={os.urandom(20).hex()}\\nBye\\n')
    email.add_attachment(b'1234', maintype='application', subtype='pdf', filename='terms.pdf')
    with smtplib.SMTP('203.0.113.7', 587) as server:
        server.starttls()
        server.login('app', 'secret')
        server.send_message(email, to_addrs=['ria@app.example', 'boss@app.example'])

class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == '/pay':
            send('Ria')
        self.send_response(200)
        self.end_headers()

HTTPServer(('127.0.0.1', int(os.environ['PORT'])), Handler).serve_forever()
";

#[test]
#[ignore = "needs Python"]
fn takes_emails_and_compares_them() {
    let start = format!("{} app.py", python());
    let project = project("outside-mail", &start, "app.py", MAIL_APP);
    let output = project.check();
    let text = without_causes(&output.stdout);
    assert!(text.starts_with("0 of 1 requests changed\n"), "{text}");

    let edited = MAIL_APP.replace("send('Ria')", "send('None')");
    project.write("app.py", &edited.replace(", 'boss@app.example'", ""));
    let output = project.check();
    let text = without_causes(&output.stdout);
    let expected = "\
GET /pay
  text.0: \"Hi Ria\" -> \"Hi None\" in an email
  to: 2 -> 1 items, gone: \"boss@app.example\" in an email

1 of 1 requests changed

These calls to other services were held back:
  an email
";
    assert!(text.starts_with(expected), "{text}");
}

const JAVA_APP: &str = "\
import com.sun.net.httpserver.HttpServer;
import java.net.*;
import java.net.http.*;
import java.nio.charset.StandardCharsets;

public class App {
    /// Through a proxy with HTTP.
    static String pay() throws Exception {
        var body = HttpRequest.BodyPublishers.ofString(\"{\\\"amount\\\": 100}\");
        var call = HttpRequest.newBuilder(URI.create(\"https://pay.example/payments\"))
            .header(\"Content-Type\", \"application/json\").POST(body).build();
        return HttpClient.newHttpClient().send(call, HttpResponse.BodyHandlers.ofString()).body();
    }

    /// Through a proxy with SOCKS.
    static void email() throws Exception {
        try (var socket = new Socket()) {
            socket.connect(new InetSocketAddress(\"203.0.113.7\", 25), 5000);
            var answers = new java.util.Scanner(socket.getInputStream());
            answers.nextLine();
            String[] lines = {\"HELO app\", \"RCPT TO:<ria@app.example>\", \"DATA\", \"Subject: Hi\\r\\n\\r\\nPaid\\r\\n.\"};
            for (var line : lines) {
                socket.getOutputStream().write((line + \"\\r\\n\").getBytes(StandardCharsets.US_ASCII));
                answers.nextLine();
            }
        }
    }

    public static void main(String[] args) throws Exception {
        var port = Integer.parseInt(System.getenv(\"PORT\"));
        var server = HttpServer.create(new InetSocketAddress(\"127.0.0.1\", port), 0);
        server.createContext(\"/health\", exchange -> exchange.sendResponseHeaders(204, -1));
        server.createContext(\"/pay\", exchange -> {
            var status = 200;
            try {
                if (!pay().equals(\"{}\")) status = 500;
                email();
            } catch (Exception error) {
                status = 500;
            }
            exchange.sendResponseHeaders(status, -1);
        });
        server.start();
    }
}
";

#[test]
#[ignore = "needs Java"]
fn holds_calls_and_emails_back_in_java() {
    let project = project("outside-java", "java App.java", "App.java", JAVA_APP);
    let edited = JAVA_APP.replace("100}", "900}").replace("nPaid", "nThanks");
    project.write("App.java", &edited);
    let output = project.check();
    let text = without_causes(&output.stdout);
    let expected = "\
GET /pay
  amount: 100 -> 900 in POST https://pay.example/payments
  text.0: \"Paid\" -> \"Thanks\" in an email

1 of 1 requests changed

These calls to other services were held back:
  POST https://pay.example/payments
  an email
";
    assert!(text.starts_with(expected), "{text}");
}

#[test]
#[ignore = "needs Node"]
fn asks_once_if_a_check_can_ask_an_ai_service() {
    let app = "\
const url = 'https://api.openai.com/v1/responses';
require('http').createServer(async (request, response) => {
  if (request.url === '/pay') await fetch(url, { method: 'POST', body: '{}' });
  response.end();
}).listen(process.env.PORT);
";
    let project = project("outside-ai", "node app.js", "app.js", app);
    auto(&project, "on");
    let question = "save_answers = [\"api.openai.com\"]";
    for asks in [true, false] {
        project.write("app.js", &format!("{app}// {asks}\n"));
        let (_, text) = auto_check(&project);
        assert_eq!(text.contains(question), asks, "{text}");
    }
}
