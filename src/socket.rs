//! WebSockets. What the app sends over one is compared like the calls it sends, and belongs to the
//! request that ran by then. So the answer to a `POST` can also be a message to someone else.

use std::net::TcpStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};
use tungstenite::client::client;
use tungstenite::handshake::client::Response;
use tungstenite::protocol::Role;
use tungstenite::{Message, WebSocket};
use ureq::http::Request;

use crate::log::{Kind, Log, Statement, Transaction};
use crate::values;

/// Fields that tell what a message is about, in most apps.
const NAMES: [&str; 3] = ["type", "event", "action"];

/// A connection that's open until the app closes it or the run ends.
pub struct Socket {
    writer: WebSocket<TcpStream>,
    is_open: Arc<AtomicBool>,
}

/// `label` is the request that opens it. `hide` takes out what differs between the versions.
pub fn open(
    request: Request<()>,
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
    reader.get_ref().set_read_timeout(None)?;
    let writer = WebSocket::from_raw_socket(reader.get_ref().try_clone()?, Role::Client, None);
    let is_open = Arc::new(AtomicBool::new(true));
    let (still_open, log) = (is_open.clone(), log.clone());
    thread::spawn(move || {
        while let Ok(message) = reader.read() {
            let Some(statement) = statement(message, &label, &hide) else {
                continue;
            };
            let moment = log.sent();
            log.add([Transaction {
                moment,
                statements: vec![statement],
            }]);
        }
        still_open.store(false, Ordering::Relaxed);
    });
    Ok((Socket { writer, is_open }, response))
}

impl Socket {
    pub fn is_open(&self) -> bool {
        self.is_open.load(Ordering::Relaxed)
    }

    /// Does nothing if the app has closed it, since that's in the log already.
    pub fn send(&mut self, message: String) {
        let _ = self.writer.send(Message::text(message));
    }
}

/// Whether a statement is one of `statement`.
pub fn is_message(sql: &str) -> bool {
    sql.contains(" on WS /")
}

fn statement(message: Message, label: &str, hide: impl Fn(&str) -> String) -> Option<Statement> {
    let (what, sent) = match message {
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

/// Such as `message "joined"`, so different kinds aren't compared with each other.
fn named(text: &str) -> String {
    let content: Value = serde_json::from_str(text).unwrap_or_default();
    let name = NAMES.iter().find_map(|name| content[name].as_str());
    name.map_or("message".into(), |name| format!("message \"{name}\""))
}
