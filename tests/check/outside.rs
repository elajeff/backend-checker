use std::fs;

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

#[test]
#[ignore = "needs Node"]
fn holds_calls_to_other_services_back_and_compares_them() {
    let requests = "[[request]]\nsend = 'GET /pay'\n";
    let project = Project::new("outside-node", requests, "{}");
    let settings = fs::read_to_string(project.0.join("backend-checker.toml")).unwrap();
    let app = format!("'\"{}\"'", test_app().display());
    project.write(
        "backend-checker.toml",
        &settings.replace(&app, "'node app.js'"),
    );
    project.write("app.js", APP);
    project.git("add .");
    project.git("-c user.name=test -c user.email=test@example.com commit --quiet -m app");

    project.write(
        "app.js",
        &APP.replace("amount: '100'", "amount: '900'")
            .replace("${paid.status} ", "${paid.status}, "),
    );
    let output = project.run(&["--full"]);
    let text = String::from_utf8(output.stdout).unwrap();
    let expected = "\
GET /pay
  answer: \"200 {} 200{}\" -> \"200, {} 200{}\"
  value 1: {\"amount\":\"100\",\"card\":\"c/1\",\"url\":\"/v1/payments/7\"} -> {\"amount\":\"900\",\"card\":\"c/1\",\"url\":\"/v1/payments/7\"} in POST https://pay.example/v1/payments/*

1 of 1 requests changed

These calls to other services were held back:
  POST https://chat.example/messages
  POST https://pay.example/v1/payments/*
The app got an empty answer. If it needs the real one, add the host to `let_through`.
";
    assert!(text.starts_with(expected), "{text}");
}
