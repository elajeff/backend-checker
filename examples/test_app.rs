//! Backend for the tests. It answers from `routes.json` in the folder it's started in, so editing
//! that file stands in for editing a backend's code:
//!
//! { "GET /health": { "status": 200, "body": {} } }

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};

use serde_json::Value;

fn main() {
    let routes: Value =
        serde_json::from_str(&std::fs::read_to_string("routes.json").unwrap()).unwrap();
    let port = std::env::var("PORT").unwrap();
    let listener = TcpListener::bind(format!("127.0.0.1:{port}")).unwrap();
    for stream in listener.incoming() {
        answer(stream.unwrap(), &routes);
    }
}

fn answer(stream: TcpStream, routes: &Value) {
    let mut reader = BufReader::new(stream);
    let mut head = Vec::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        if line.trim().is_empty() {
            break;
        }
        head.push(line);
    }
    let Some(first) = head.first() else { return };
    let length = head
        .iter()
        .find_map(|line| {
            line.to_lowercase()
                .strip_prefix("content-length:")?
                .trim()
                .parse()
                .ok()
        })
        .unwrap_or(0);
    let mut sent = vec![0; length];
    reader.read_exact(&mut sent).unwrap();

    let route = &routes[first.rsplit_once(' ').unwrap().0];
    let status = route["status"].as_u64().unwrap_or(404);
    let body = route["body"].to_string();
    write!(
        reader.into_inner(),
        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
}
