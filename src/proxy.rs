use std::collections::{HashMap, VecDeque};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::net::{Ipv6Addr, Shutdown, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::parameters;

/// How long after the last request a late statement can still come.
pub const LATEST: Duration = Duration::from_secs(5);

/// What the app was doing when a statement was sent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Moment {
    #[default]
    Startup,
    ReadyCheck,
    /// Nobody was asking for anything.
    Idle,
    /// Answering this one. The first is 0.
    Request(usize),
    /// Done with the last one at that time, and idle after `LATEST`.
    After(Instant),
}

/// Statements between two points where the connection was outside a transaction.
#[derive(Clone, Debug, PartialEq)]
pub struct Transaction {
    /// When the first statement was sent.
    pub moment: Moment,
    pub statements: Vec<Statement>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Statement {
    pub sql: String,
    /// What was sent for `$1`, `$2` and so on.
    pub parameters: Vec<String>,
}

/// Sits between the app and Postgres and notes the statements that go through. With SQLite nothing
/// goes through, and `follow.py` tells it the statements.
pub struct Proxy {
    pub port: u16,
    log: Arc<Mutex<Log>>,
}

#[derive(Default)]
struct Log {
    moment: Moment,
    /// When something was sent last, by the app or by Postgres.
    last_message: Option<Instant>,
    transactions: Vec<Transaction>,
    connections: Vec<JoinHandle<()>>,
}

impl Log {
    /// Call this when something is sent. Returns the moment it belongs to.
    fn sent(&mut self) -> Moment {
        self.last_message = Some(Instant::now());
        match self.moment {
            Moment::After(done) if done.elapsed() > LATEST => Moment::Idle,
            moment => moment,
        }
    }
}

impl Proxy {
    pub fn start(database_port: u16) -> Result<Self> {
        Self::listen(move |client, log| pass_on(client, database_port, log))
    }

    pub fn for_sqlite() -> Result<Self> {
        Self::listen(read_told)
    }

    fn listen(
        handle: impl Fn(TcpStream, &Mutex<Log>) -> io::Result<()> + Copy + Send + 'static,
    ) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        // An app that connects to `localhost` tries this one first, and on Windows it takes two
        // seconds to give up.
        let ipv6 = TcpListener::bind((Ipv6Addr::LOCALHOST, port)).ok();
        let log = Arc::new(Mutex::new(Log::default()));
        for listener in [Some(listener), ipv6].into_iter().flatten() {
            let shared = Arc::clone(&log);
            thread::spawn(move || {
                for client in listener.incoming().flatten() {
                    let log = Arc::clone(&shared);
                    // A dropped connection ends in an error here, and the app sees it too.
                    let connection = thread::spawn(move || {
                        let _ = handle(client, &log);
                    });
                    shared.lock().unwrap().connections.push(connection);
                }
            });
        }
        Ok(Self { port, log })
    }

    pub fn set_moment(&self, moment: Moment) {
        self.log.lock().unwrap().moment = moment;
    }

    pub fn last_message(&self) -> Option<Instant> {
        self.log.lock().unwrap().last_message
    }

    /// The ones that finished since the last call.
    pub fn take_transactions(&self) -> Vec<Transaction> {
        std::mem::take(&mut self.log.lock().unwrap().transactions)
    }

    /// Waits for the connections to end, so the app has to be stopped first. Returns `None` if
    /// there never was one.
    pub fn finish(self) -> Option<Vec<Transaction>> {
        let connections = std::mem::take(&mut self.log.lock().unwrap().connections);
        if connections.is_empty() {
            return None;
        }
        for connection in connections {
            let _ = connection.join();
        }
        Some(self.take_transactions())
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

fn pass_on(mut client: TcpStream, database_port: u16, log: &Mutex<Log>) -> io::Result<()> {
    let mut server = TcpStream::connect(("127.0.0.1", database_port))?;
    client.set_nodelay(true)?;
    server.set_nodelay(true)?;
    pass_startup(&mut client, &mut server)?;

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
    log.lock().unwrap().transactions.extend(pending.take());
    Ok(())
}

/// The first message has no type byte. Encryption is refused, or the statements would be hidden.
fn pass_startup(client: &mut TcpStream, server: &mut TcpStream) -> io::Result<()> {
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
        return server.write_all(&[&length[..], &body].concat());
    }
}

fn read_statements(
    client: &TcpStream,
    server: &TcpStream,
    pending: &Mutex<Pending>,
    log: &Mutex<Log>,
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
        let moment = log.lock().unwrap().sent();
        match header[0] {
            // Query
            b'Q' => {
                let mut pending = pending.lock().unwrap();
                let parameters = Vec::new();
                let sql = text();
                pending
                    .sending
                    .push((moment, Statement { sql, parameters }));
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
                    let statement = Statement { sql, parameters };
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
    log: &Mutex<Log>,
) -> io::Result<()> {
    let (mut server, mut client) = buffered(server, client);
    loop {
        let (header, body) = read_message(&mut server, &mut client)?;
        // ReadyForQuery
        if header[0] == b'Z' {
            let finished = pending.lock().unwrap().ready_for_query(body[0]);
            let mut log = log.lock().unwrap();
            log.last_message = Some(Instant::now());
            log.transactions.extend(finished);
        }
        client.write_all(&header)?;
        client.write_all(&body)?;
    }
}

/// Reads the statements of a connection to a SQLite file, each after its length. An empty one means
/// that another connection starts. The app waits for the answer, so none of them can be taken for one
/// of the next request.
fn read_told(mut client: TcpStream, log: &Mutex<Log>) -> io::Result<()> {
    client.set_nodelay(true)?;
    let mut pending = Pending::default();
    let mut is_open = false;
    let mut length = [0; 4];
    while client.read_exact(&mut length).is_ok() {
        let sql = String::from_utf8_lossy(&read_body(&mut client, length)?).into_owned();
        let mut words = sql.split_whitespace().map(str::to_uppercase);
        match words.next().as_deref() {
            Some("BEGIN") => is_open = true,
            Some("COMMIT" | "END") | None => is_open = false,
            Some("ROLLBACK") if words.all(|word| word != "TO") => is_open = false,
            _ => {}
        }
        let mut log = log.lock().unwrap();
        let moment = log.sent();
        let parameters = Vec::new();
        pending
            .transaction
            .push((moment, Statement { sql, parameters }));
        if !is_open {
            log.transactions.extend(pending.take());
        }
        drop(log);
        client.write_all(&[0])?;
    }
    log.lock().unwrap().transactions.extend(pending.take());
    Ok(())
}

type Reader<'a> = BufReader<&'a TcpStream>;
type Writer<'a> = BufWriter<&'a TcpStream>;

/// Every row is a message, and passing them on one by one makes a query with many rows slow.
fn buffered<'a>(from: &'a TcpStream, to: &'a TcpStream) -> (Reader<'a>, Writer<'a>) {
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
        Statement {
            sql: sql.into(),
            parameters: Vec::new(),
        }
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
