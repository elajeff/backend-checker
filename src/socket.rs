//! WebSockets. What the app sends over one is compared like the calls it sends, and belongs to the
//! request that ran by then. So the answer to a `POST` can also be a message to someone else.

use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{Value, json};
use tungstenite::client::client;
use tungstenite::handshake::client::Response;
use tungstenite::protocol::Role;
use tungstenite::{Message, Utf8Bytes, WebSocket};
use ureq::http::Request;

use crate::log::{Kind, Log, Statement, Transaction};
use crate::values;

/// Fields that tell what a message is about, in most apps.
const NAMES: [&str; 3] = ["type", "event", "action"];

/// A connection that's open until the app closes it or the run ends.
pub struct Socket {
    writer: WebSocket<TcpStream>,
    is_open: Arc<AtomicBool>,
    /// Only with Socket.IO.
    events: Option<Events>,
}

/// The names of the events that were sent to the app. Its answers only have their positions.
type Events = Arc<Mutex<Vec<String>>>;

/// The whole path if it's one of Socket.IO, which has its own rules for messages:
/// https://socket.io/docs/v4/socket-io-protocol/
pub fn socket_io_path(path: &str) -> Option<String> {
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    if !path.trim_end_matches('/').ends_with("/socket.io") {
        return None;
    }
    let and = if query.is_empty() { "" } else { "&" };
    let path = path.trim_end_matches('/');
    Some(format!("{path}/?EIO=4&transport=websocket{and}{query}"))
}

/// `label` is the request that opens it, and `login` what Socket.IO sends along. `hide` takes out what differs between the versions.
pub fn open(
    request: Request<()>,
    login: Option<String>,
    longest: Duration,
    label: String,
    log: &Log,
    hide: impl Fn(&str) -> String + Send + 'static,
) -> tungstenite::Result<(Socket, Response)> {
    let address = request.uri().authority().map(|address| address.as_str());
    let stream = TcpStream::connect(address.unwrap_or_default())?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(longest))?;
    let (mut reader, response) = client(request, stream).map_err(|error| match error {
        tungstenite::HandshakeError::Failure(error) => error,
        tungstenite::HandshakeError::Interrupted(_) => {
            tungstenite::Error::Io(std::io::ErrorKind::TimedOut.into())
        }
    })?;
    let events = login.as_ref().map(|_| Events::default());
    let first = login.map(|login| log_in(&mut reader, &login)).transpose()?;
    reader.get_ref().set_read_timeout(None)?;
    let writer = WebSocket::from_raw_socket(reader.get_ref().try_clone()?, Role::Client, None);
    let is_open = Arc::new(AtomicBool::new(true));
    let socket = Socket {
        writer,
        is_open: is_open.clone(),
        events: events.clone(),
    };
    let log = log.clone();
    let mut first = first.into_iter();
    thread::spawn(move || {
        while let Some(message) = first.next().or_else(|| reader.read().ok()) {
            if events.is_some() && message == PING {
                let _ = reader.send(PONG);
                continue;
            }
            let Some(statement) = statement(message, &label, events.as_ref(), &hide) else {
                continue;
            };
            let moment = log.sent();
            log.add([Transaction {
                moment,
                statements: vec![statement],
            }]);
        }
        is_open.store(false, Ordering::Relaxed);
    });
    Ok((socket, response))
}

/// Socket.IO asks this from time to time, and closes the connection without an answer.
const PING: Message = Message::Text(Utf8Bytes::from_static("2"));
const PONG: Message = Message::Text(Utf8Bytes::from_static("3"));

/// Returns the message that says whether the app let the user in. It ignores what comes before that.
fn log_in(reader: &mut WebSocket<TcpStream>, login: &str) -> tungstenite::Result<Message> {
    loop {
        let message = reader.read()?;
        match message.to_text().unwrap_or_default().as_bytes() {
            [b'0', ..] => reader.send(Message::text(format!("40{login}")))?,
            [b'4', b'0' | b'4', ..] => return Ok(message),
            _ => {}
        }
    }
}

impl Socket {
    pub fn is_open(&self) -> bool {
        self.is_open.load(Ordering::Relaxed)
    }

    /// Does nothing if the app has closed it, since that's in the log already.
    pub fn send(&mut self, mut message: String) -> Result<()> {
        if let Some(events) = &self.events {
            let list: Value = serde_json::from_str(&message).unwrap_or_default();
            let event = list[0].as_str().context(
                "over Socket.IO a message is a list with the name of the event, such as \
                 `[\"join\", { room = 1 }]`",
            )?;
            let mut events = events.lock().unwrap();
            // With a number, the app can answer it.
            message = format!("42{}{message}", events.len());
            events.push(event.into());
        }
        let _ = self.writer.send(Message::text(message));
        Ok(())
    }
}

/// Whether a statement is one of `statement`.
pub fn is_message(sql: &str) -> bool {
    sql.contains(" on WS /")
}

fn statement(
    message: Message,
    label: &str,
    events: Option<&Events>,
    hide: impl Fn(&str) -> String,
) -> Option<Statement> {
    let (what, sent) = match message {
        Message::Text(text) if let Some(events) = events => {
            socket_io_message(&hide(&text), &events.lock().unwrap())?
        }
        Message::Text(text) => {
            let text = hide(&text);
            (named(&text), text)
        }
        Message::Binary(bytes) => ("binary message".into(), values::summary(&bytes)),
        Message::Close(frame) => {
            let (code, reason) = frame
                .map(|frame| (u16::from(frame.code), hide(&frame.reason)))
                .unwrap_or_default();
            let sent = json!({ "code": code, "reason": reason });
            ("close".into(), sent.to_string())
        }
        _ => return None,
    };
    Some(Statement {
        sql: format!("{what} on {label}"),
        parameters: vec![sent],
        kind: Kind::Passed,
    })
}

/// `42["joined",{"user":"ria"}]` is an event, and `430[true]` the answer to the first one that was
/// sent. With 45 and 46, files come in the next messages.
fn socket_io_message(text: &str, events: &[String]) -> Option<(String, String)> {
    let (kind, rest) = text.split_at_checked(2)?;
    let start = rest.find(['[', '{']).unwrap_or(rest.len());
    let (number, content) = rest.split_at(start);
    let content: Value = serde_json::from_str(content).unwrap_or_default();
    let (what, sent) = match (kind, content) {
        ("42" | "45", Value::Array(mut sent)) if !sent.is_empty() => {
            (format!("message {}", sent.remove(0)), sent)
        }
        ("43" | "46", Value::Array(sent)) => {
            let number: usize = number.rsplit('-').next()?.parse().ok()?;
            (format!("answer to \"{}\"", events.get(number)?), sent)
        }
        ("44", content) => ("refused connection".into(), vec![content]),
        ("41", _) => ("close".into(), Vec::new()),
        _ => return None,
    };
    // Mostly it's only one, and then its fields have shorter names.
    let sent = <[Value; 1]>::try_from(sent).map_or_else(Value::from, |[only]| only);
    Some((what, sent.to_string()))
}

/// Such as `message "joined"`, so different kinds aren't compared with each other.
fn named(text: &str) -> String {
    let content: Value = serde_json::from_str(text).unwrap_or_default();
    let name = NAMES.iter().find_map(|name| content[name].as_str());
    name.map_or("message".into(), |name| format!("message \"{name}\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_messages_of_socket_io() {
        let read = |text| {
            let events = ["join".to_string(), "file".to_string()];
            socket_io_message(text, &events)
        };
        let is = |what: &str, sent: &str| Some((what.to_string(), sent.to_string()));
        let joined = r#"42["joined",{"user":"ria"}]"#;
        assert_eq!(read(joined), is(r#"message "joined""#, r#"{"user":"ria"}"#));
        assert_eq!(read(r#"42["a",1,2]"#), is(r#"message "a""#, "[1,2]"));
        assert_eq!(read("431[true]"), is(r#"answer to "file""#, "true"));
        assert_eq!(read(r#"461-0["b"]"#), is(r#"answer to "join""#, r#""b""#));
        let refused = r#"44{"message":"sign in"}"#;
        assert_eq!(
            read(refused),
            is("refused connection", r#"{"message":"sign in"}"#)
        );
        assert_eq!(read("41"), is("close", "[]"));
        assert_eq!(read(r#"40{"sid":"a"}"#), None);
    }

    #[test]
    fn completes_the_path_of_socket_io() {
        let complete = "/api/socket.io/?EIO=4&transport=websocket&room=1";
        let path = socket_io_path("/api/socket.io?room=1");
        assert_eq!(path.as_deref(), Some(complete));
        assert_eq!(socket_io_path("/chat"), None);
    }
}
