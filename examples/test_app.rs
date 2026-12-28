//! Backend for the tests. It answers from `routes.json` in the folder it's started in, so editing
//! that file stands in for editing a backend's code:
//!
//! { "GET /health": { "status": 200, "body": {} } }
//!
//! `sql` is a list of statements to run, and the rows a SELECT returns become the body. The ones in
//! `after` run after the answer, and with `late` that takes 300 ms every other time. `later` is a
//! statement to run 700 ms after it, or 2.5 s in the second run of the old version. `background` is a
//! statement to run every 130 ms, or every `background_wait`. The port goes into `port.txt`, and replaces `{port}` in the routes, for values
//! that are different on every start. `{folder}` is replaced by the folder it runs in. `needs` is
//! text the request has to contain, or it gets a 401. `cookie` sets a cookie. Status 0 closes the
//! connection without an answer, and `hang` leaves it open. `wait` is how many milliseconds an answer
//! takes.
//!
//! `socket` makes it a WebSocket and is the first message, and `reply` answers every message to it.
//! `tell` is a message to every open one.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

use postgres::{Client, NoTls, SimpleQueryMessage};
use serde_json::{Value, json};
use tungstenite::protocol::Role;
use tungstenite::{Message, WebSocket};

fn main() {
    let port = std::env::var("PORT").unwrap();
    let folder = std::env::current_dir().unwrap();
    let folder = folder.display().to_string().replace('\\', "\\\\");
    let routes = std::fs::read_to_string("routes.json").unwrap();
    let routes = routes.replace("{port}", &port).replace("{folder}", &folder);
    let routes: Value = serde_json::from_str(&routes).unwrap();
    std::fs::write("port.txt", &port).unwrap();
    let mut database = std::env::var("DATABASE_URL")
        .ok()
        .map(|url| Client::connect(&url, NoTls).unwrap());
    if let Some(statement) = routes["background"].as_str() {
        let statement = statement.to_string();
        let mut database = Client::connect(&std::env::var("DATABASE_URL").unwrap(), NoTls).unwrap();
        let wait = routes["background_wait"].as_u64().unwrap_or(130);
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_millis(wait));
                database.execute(&statement, &[]).unwrap();
            }
        });
    }
    let listener = TcpListener::bind(format!("127.0.0.1:{port}")).unwrap();
    let mut sockets = Vec::new();
    for stream in listener.incoming() {
        let stream = stream.unwrap();
        let mut start = [0; 100];
        let length = stream.peek(&mut start).unwrap_or(0);
        let start = String::from_utf8_lossy(&start[..length]);
        let route = &routes[start.split(" HTTP").next().unwrap()];
        if !route["socket"].is_null() {
            sockets.push(open_socket(stream, route.clone()));
            continue;
        }
        if !route["tell"].is_null() {
            let told = |socket: &mut Socket| socket.send(message(&route["tell"])).is_ok();
            sockets.retain_mut(told);
        }
        answer(stream, &routes, database.as_mut());
    }
}

type Socket = WebSocket<TcpStream>;

fn message(content: &Value) -> Message {
    Message::text(content.to_string())
}

/// Returns another end to send with.
fn open_socket(stream: TcpStream, route: Value) -> Socket {
    let other = stream.try_clone().unwrap();
    let mut socket = tungstenite::accept(stream).unwrap();
    socket.send(message(&route["socket"])).unwrap();
    std::thread::spawn(move || {
        while socket.read().is_ok_and(|message| message.is_text()) {
            socket.send(message(&route["reply"])).unwrap();
        }
    });
    WebSocket::from_raw_socket(other, Role::Server, None)
}

fn answer(stream: TcpStream, routes: &Value, mut database: Option<&mut Client>) {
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
    let request = head.concat() + &String::from_utf8(sent).unwrap();
    let allowed = request.contains(route["needs"].as_str().unwrap_or_default());
    if route["hang"] == true {
        std::mem::forget(reader);
        return;
    }
    std::thread::sleep(Duration::from_millis(route["wait"].as_u64().unwrap_or(0)));
    let status = match allowed {
        true => route["status"].as_u64().unwrap_or(404),
        false => 401,
    };
    if status == 0 {
        return;
    }
    let cookie = route["cookie"].as_str().unwrap_or("none=");
    let mut run = |statements: &Value| Some(rows(database.as_deref_mut()?, statements.as_array()?));
    let rows = run(&route["sql"]);
    let body = rows.as_ref().unwrap_or(&route["body"]).to_string();
    write!(
        reader.into_inner(),
        "HTTP/1.1 {status} X\r\nset-cookie: {cookie}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    if route["late"] == true && std::fs::remove_file("late.txt").is_err() {
        std::fs::write("late.txt", "").unwrap();
        std::thread::sleep(Duration::from_millis(300));
    }
    run(&route["after"]);
    if let Some(statement) = route["later"].as_str() {
        let statement = statement.to_string();
        std::thread::spawn(move || {
            let url = std::env::var("DATABASE_URL").unwrap();
            // The check looks for a second, or longer if the two runs of the old version differ.
            let wait = if url.contains("_again_") { 2500 } else { 700 };
            std::thread::sleep(Duration::from_millis(wait));
            let mut database = Client::connect(&url, NoTls).unwrap();
            database.execute(&statement, &[]).unwrap();
        });
    }
}

/// Reads with a plain query and writes with a prepared statement, to cover both protocols.
fn rows(database: &mut Client, statements: &[Value]) -> Value {
    let mut rows = Vec::new();
    for statement in statements {
        let statement = statement.as_str().unwrap();
        if !statement.starts_with("SELECT") {
            database.execute(statement, &[]).unwrap();
            continue;
        }
        for message in database.simple_query(statement).unwrap() {
            if let SimpleQueryMessage::Row(row) = message {
                rows.push((0..row.len()).map(|i| json!(row.get(i))).collect::<Value>());
            }
        }
    }
    Value::Array(rows)
}
