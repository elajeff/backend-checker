use std::collections::{HashMap, VecDeque};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::net::{Ipv6Addr, Shutdown, TcpListener, TcpStream};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread::{self, JoinHandle};

use anyhow::Result;
use regex::Regex;

use crate::database::Server;
use crate::log::{Kind, Log, Moment, Statement, Transaction};
use crate::parameters;

/// Sits between the app and Postgres and notes the statements that go through. With SQLite nothing
/// goes through, and `follow.py` tells it the statements.
pub struct Proxy {
    pub port: u16,
    connections: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

impl Proxy {
    pub fn start(server: &Server, log: &Log) -> Result<Self> {
        let (port, original, log) = (server.port(), server.name.clone(), log.clone());
        Self::listen(move |client| pass_on(client, port, &original, &log))
    }

    pub fn for_sqlite(log: &Log) -> Result<Self> {
        let log = log.clone();
        Self::listen(move |client| read_told(client, &log))
    }

    /// Calls `handle` for every connection, each in its own thread.
    pub fn listen(
        handle: impl Fn(TcpStream) -> io::Result<()> + Clone + Send + 'static,
    ) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        // An app that connects to `localhost` tries this one first, and on Windows it takes two
        // seconds to give up.
        let ipv6 = TcpListener::bind((Ipv6Addr::LOCALHOST, port)).ok();
        let connections = Arc::new(Mutex::new(Vec::new()));
        for listener in [Some(listener), ipv6].into_iter().flatten() {
            let (handle, connections) = (handle.clone(), Arc::clone(&connections));
            thread::spawn(move || {
                for client in listener.incoming().flatten() {
                    let handle = handle.clone();
                    // A dropped connection ends in an error here, and the app sees it too.
                    let connection = thread::spawn(move || {
                        let _ = handle(client);
                    });
                    connections.lock().unwrap().push(connection);
                }
            });
        }
        Ok(Self { port, connections })
    }

    /// Waits for the connections to end, so the app has to be stopped first. Returns whether there
    /// ever was one.
    pub fn finish(self) -> bool {
        let connections = std::mem::take(&mut *self.connections.lock().unwrap());
        let was_used = !connections.is_empty();
        for connection in connections {
            let _ = connection.join();
        }
        was_used
    }
}

fn query(sql: String, parameters: Vec<String>) -> Statement {
    let kind = Kind::Query;
    Statement {
        sql,
        parameters,
        kind,
    }
}

/// Statements of one connection that aren't part of a finished transaction yet.
#[derive(Default)]
struct Pending {
    sending: Vec<(Moment, Statement)>,
    /// Statements up to each Query or Sync message. Postgres answers every one of those with a
    /// ReadyForQuery, which says whether a transaction is still open.
    batches: VecDeque<Vec<(Moment, Statement)>>,
    transaction: Vec<(Moment, Statement)>,
}

impl Pending {
    fn ready_for_query(&mut self, status: u8) -> Option<Transaction> {
        self.transaction
            .extend(self.batches.pop_front().unwrap_or_default());
        if status == b'I' { self.take() } else { None }
    }

    fn take(&mut self) -> Option<Transaction> {
        let statements = std::mem::take(&mut self.transaction);
        let moment = statements.first()?.0;
        Some(Transaction {
            moment,
            statements: statements
                .into_iter()
                .map(|(_, statement)| statement)
                .collect(),
        })
    }
}

fn pass_on(mut client: TcpStream, database_port: u16, original: &str, log: &Log) -> io::Result<()> {
    let mut server = TcpStream::connect(("127.0.0.1", database_port))?;
    client.set_nodelay(true)?;
    server.set_nodelay(true)?;
    pass_startup(&mut client, &mut server, original)?;

    let pending = Mutex::new(Pending::default());
    thread::scope(|scope| {
        scope.spawn(|| {
            let _ = read_answers(&server, &client, &pending, log);
            let _ = client.shutdown(Shutdown::Both);
        });
        let _ = read_statements(&client, &server, &pending, log);
        let _ = server.shutdown(Shutdown::Both);
    });

    let mut pending = pending.into_inner().unwrap();
    let cut_off = pending.batches.drain(..).flatten().collect::<Vec<_>>();
    pending.transaction.extend(cut_off);
    log.add(pending.take());
    Ok(())
}

/// The first message has no type byte. Encryption is refused, or the statements would be hidden.
fn pass_startup(client: &mut TcpStream, server: &mut TcpStream, original: &str) -> io::Result<()> {
    const SSL_REQUEST: [u8; 4] = 80877103_u32.to_be_bytes();
    const GSS_REQUEST: [u8; 4] = 80877104_u32.to_be_bytes();
    loop {
        let mut length = [0; 4];
        client.read_exact(&mut length)?;
        let body = read_body(client, length)?;
        if body == SSL_REQUEST || body == GSS_REQUEST {
            client.write_all(b"N")?;
            continue;
        }
        if opens(&body, original) {
            client.write_all(&refused(original))?;
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        return server.write_all(&[&length[..], &body].concat());
    }
}

/// After the version of the protocol come names and values, each with a zero at the end.
fn opens(startup: &[u8], database: &str) -> bool {
    let texts = startup
        .get(4..)
        .unwrap_or_default()
        .split(|byte| *byte == 0);
    let texts: Vec<_> = texts.collect();
    let wanted = [&b"database"[..], database.as_bytes()];
    texts.as_chunks::<2>().0.contains(&wanted)
}

/// An error for an app that would use the original instead of its copy.
fn refused(database: &str) -> Vec<u8> {
    let text = format!(
        "SFATAL\0VFATAL\0C3D000\0Mbackend-checker: this opens the original database {database}. Read the name \
         from the variable that has {{db_name}}\0\0"
    );
    let length = text.len() as u32 + 4;
    [b"E", &length.to_be_bytes()[..], text.as_bytes()].concat()
}

fn read_statements(
    client: &TcpStream,
    server: &TcpStream,
    pending: &Mutex<Pending>,
    log: &Log,
) -> io::Result<()> {
    let (mut client, mut server) = buffered(client, server);
    let mut prepared = HashMap::new();
    loop {
        let (header, body) = read_message(&mut client, &mut server)?;
        let mut rest = &body[..];
        let mut text = || {
            let end = rest.iter().position(|byte| *byte == 0);
            let (text, after) = rest.split_at(end.unwrap_or(rest.len()));
            rest = after.get(1..).unwrap_or_default();
            String::from_utf8_lossy(text).into_owned()
        };
        let moment = log.sent();
        match header[0] {
            // Query
            b'Q' => {
                let mut pending = pending.lock().unwrap();
                pending.sending.push((moment, query(text(), Vec::new())));
                let batch = std::mem::take(&mut pending.sending);
                pending.batches.push_back(batch);
            }
            // Parse: statement name, SQL, types
            b'P' => {
                let (name, sql) = (text(), text());
                let types = parameters::types(rest);
                prepared.insert(name, (sql, types));
            }
            // Bind: portal name, statement name, parameters
            b'B' => {
                let (_portal, name) = (text(), text());
                if let Some((sql, types)) = prepared.get(&name) {
                    let sql = sql.clone();
                    let parameters = parameters::read(rest, types).unwrap_or_default();
                    let statement = query(sql, parameters);
                    pending.lock().unwrap().sending.push((moment, statement));
                }
            }
            // Sync and FunctionCall
            b'S' | b'F' => {
                let mut pending = pending.lock().unwrap();
                let batch = std::mem::take(&mut pending.sending);
                pending.batches.push_back(batch);
            }
            _ => {}
        }
        server.write_all(&header)?;
        server.write_all(&body)?;
    }
}

fn read_answers(
    server: &TcpStream,
    client: &TcpStream,
    pending: &Mutex<Pending>,
    log: &Log,
) -> io::Result<()> {
    let (mut server, mut client) = buffered(server, client);
    loop {
        let (header, body) = read_message(&mut server, &mut client)?;
        // ReadyForQuery
        if header[0] == b'Z' {
            let finished = pending.lock().unwrap().ready_for_query(body[0]);
            log.answered();
            log.add(finished);
        }
        client.write_all(&header)?;
        client.write_all(&body)?;
    }
}

/// Puts the statements of a connection into the log by transaction, where only their text says when
/// one starts and ends.
pub struct Told {
    log: Log,
    pending: Pending,
    is_open: bool,
    /// Every statement starts a transaction if there isn't one, as Python's drivers want it.
    is_manual: bool,
}

impl Told {
    pub fn new(log: &Log) -> Self {
        Self {
            log: log.clone(),
            pending: Pending::default(),
            is_open: false,
            is_manual: false,
        }
    }

    /// Reads whether the connection starts transactions by itself.
    pub fn set(&mut self, sql: &str) {
        static MANUAL: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?i)^\s*SET\s+(SESSION\s+|@@)?(SESSION\.)?autocommit\s*=\s*(\w+)").unwrap()
        });
        if let Some(set) = MANUAL.captures(sql) {
            self.is_manual = ["0", "OFF", "FALSE"].contains(&&*set[3].to_uppercase());
            self.is_open = false;
        }
    }

    pub fn add(&mut self, moment: Moment, statement: Statement) {
        let sql = statement.sql.to_uppercase();
        let mut words = sql.split_whitespace();
        self.is_open = match words.next() {
            Some("BEGIN" | "START") => true,
            Some("COMMIT" | "END") | None => false,
            Some("ROLLBACK") if words.all(|word| word != "TO") => false,
            _ => self.is_open || self.is_manual,
        };
        self.set(&statement.sql);
        self.pending.transaction.push((moment, statement));
        if !self.is_open {
            self.log.add(self.pending.take());
        }
    }

    pub fn reset(&mut self) {
        self.log.add(self.pending.take());
        (self.is_open, self.is_manual) = (false, false);
    }
}

impl Drop for Told {
    fn drop(&mut self) {
        self.log.add(self.pending.take());
    }
}

/// Reads the statements of a connection to a SQLite file, each after its length. An empty one means
/// that another connection starts. The app waits for the answer, so none of them can be taken for one
/// of the next request.
fn read_told(mut client: TcpStream, log: &Log) -> io::Result<()> {
    client.set_nodelay(true)?;
    let mut told = Told::new(log);
    let mut length = [0; 4];
    while client.read_exact(&mut length).is_ok() {
        let sql = String::from_utf8_lossy(&read_body(&mut client, length)?).into_owned();
        told.add(log.sent(), query(sql, Vec::new()));
        client.write_all(&[0])?;
    }
    Ok(())
}

pub type Reader<'a> = BufReader<&'a TcpStream>;
pub type Writer<'a> = BufWriter<&'a TcpStream>;

/// Every row is a message, and passing them on one by one makes a query with many rows slow.
pub fn buffered<'a>(from: &'a TcpStream, to: &'a TcpStream) -> (Reader<'a>, Writer<'a>) {
    const SIZE: usize = 64 * 1024;
    (
        BufReader::with_capacity(SIZE, from),
        BufWriter::with_capacity(SIZE, to),
    )
}

/// The next message of one side, after passing on the ones before it if there's nothing to read
/// yet. The other side could be waiting for them.
fn read_message(from: &mut Reader, to: &mut Writer) -> io::Result<([u8; 5], Vec<u8>)> {
    if from.buffer().is_empty() {
        to.flush()?;
    }
    let mut header = [0; 5];
    from.read_exact(&mut header)?;
    let length = [header[1], header[2], header[3], header[4]];
    Ok((header, read_body(from, length)?))
}

/// The length counts its own four bytes.
fn read_body(from: &mut impl Read, length: [u8; 4]) -> io::Result<Vec<u8>> {
    let length = u32::from_be_bytes(length)
        .checked_sub(4)
        .ok_or(io::ErrorKind::InvalidData)?;
    let mut body = vec![0; length as usize];
    from.read_exact(&mut body)?;
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn statement(sql: &str) -> Statement {
        query(sql.into(), Vec::new())
    }

    #[test]
    fn groups_statements_by_transaction() {
        let mut pending = Pending::default();
        for (request, sql) in [(3, "BEGIN"), (3, "INSERT"), (4, "COMMIT"), (5, "SELECT")] {
            let moment = Moment::Request(request);
            pending.batches.push_back(vec![(moment, statement(sql))]);
        }
        assert_eq!(pending.ready_for_query(b'T'), None);
        assert_eq!(pending.ready_for_query(b'T'), None);
        let transaction = |request, statements: &[&str]| {
            Some(Transaction {
                moment: Moment::Request(request),
                statements: statements.iter().map(|sql| statement(sql)).collect(),
            })
        };
        // The commit came during request 4, but the work belongs to request 3.
        assert_eq!(
            pending.ready_for_query(b'I'),
            transaction(3, &["BEGIN", "INSERT", "COMMIT"])
        );
        assert_eq!(pending.ready_for_query(b'I'), transaction(5, &["SELECT"]));
    }
}
