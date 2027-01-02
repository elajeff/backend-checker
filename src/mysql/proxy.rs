//! Reads the messages between an app and MySQL or MariaDB:
//! https://dev.mysql.com/doc/dev/mysql-server/latest/PAGE_PROTOCOL.html

use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread;

use anyhow::Result;
use regex::{Captures, Regex};

use super::Server;
use crate::log::{Log, Statement};
use crate::parameters::text;
use crate::proxy::{Proxy, Reader, Told, Writer, buffered};
use crate::sql;

/// Notes the statements that go through. `copy` is the database the app should use.
pub fn start(server: &Server, copy: &str, log: &Log) -> Result<Proxy> {
    let names = Arc::new(Names::new(&server.name, copy));
    let (port, log) = (server.port(), log.clone());
    Proxy::listen(move |client| pass_on(client, port, &names, &log))
}

struct Names {
    /// The project's own database. It can be on the same server, and the app could still use it.
    original: String,
    copy: String,
    /// Finds statements that use the original.
    in_statement: Regex,
}

impl Names {
    fn new(original: &str, copy: &str) -> Self {
        let place = "from|join|into|update|table|call";
        let quoted = regex::escape(original);
        let statement =
            format!(r"(?i)\b(?:{place})\s+(?:`{quoted}`|{quoted})\s*\.|^use\s+`?{quoted}`?$");
        Self {
            original: original.into(),
            copy: copy.into(),
            in_statement: Regex::new(&statement).unwrap(),
        }
    }

    /// Prisma puts the database in front of every table, and each version has another one.
    fn without_copy(&self, sql: &str) -> String {
        let place = format!("`{}`.", self.copy);
        standard(&sql.replace(&place, "")).replace(&self.copy, &self.original)
    }
}

const HEADER: usize = 4;
const SSL: u32 = 1 << 11;
const COMPRESS: u32 = 1 << 5;
const ZSTD: u32 = 1 << 26;
/// Puts more between the parameters of a statement.
const QUERY_ATTRIBUTES: u32 = 1 << 27;
const CONNECT_WITH_DATABASE: u32 = 1 << 3;
const LENGTH_IN_ONE_BYTE: u32 = 1 << 15;

/// Statements that wait for their number, and the ones that have it.
#[derive(Default)]
struct Prepared {
    waiting: VecDeque<String>,
    ready: HashMap<u32, Ready>,
    last: u32,
}

#[derive(Default)]
struct Ready {
    sql: String,
    parameters: usize,
    /// They're only sent the first time.
    types: Vec<u8>,
}

fn pass_on(mut client: TcpStream, port: u16, names: &Names, log: &Log) -> io::Result<()> {
    let mut server = TcpStream::connect(("127.0.0.1", port))?;
    client.set_nodelay(true)?;
    server.set_nodelay(true)?;
    let mut greeting = read_packet(&mut server)?;
    without_encryption(&mut greeting);
    client.write_all(&greeting)?;
    let mut login = read_packet(&mut client)?;
    without_attributes(&mut login);
    if database(&login[HEADER..]).is_some_and(|name| name == names.original.as_bytes()) {
        return client.write_all(&refused(&names.original, login[3] + 1));
    }
    server.write_all(&login)?;

    let prepared = Mutex::new(Prepared::default());
    thread::scope(|scope| {
        scope.spawn(|| {
            let _ = read_answers(&server, &client, &prepared, log);
            let _ = client.shutdown(Shutdown::Both);
        });
        let _ = read_commands(&client, &server, &prepared, names, log);
        let _ = server.shutdown(Shutdown::Both);
    });
    Ok(())
}

/// Takes what would hide the statements out of the features that the server offers.
fn without_encryption(greeting: &mut [u8]) {
    let mut start = greeting.iter().skip(HEADER + 1);
    let Some(version) = start.position(|byte| *byte == 0) else {
        return;
    };
    // After the version come the number of the connection, 8 random bytes and an empty one.
    let lower = HEADER + 1 + version + 1 + 4 + 8 + 1;
    // Between the halves are the character set and the status.
    let upper = lower + 2 + 1 + 2;
    // An error, such as too many connections, has none of that.
    if greeting[HEADER] != 10 || greeting.len() < upper + 13 {
        return;
    }
    let hidden = (SSL | COMPRESS | ZSTD | QUERY_ATTRIBUTES).to_le_bytes();
    for (index, place) in [lower, lower + 1, upper, upper + 1].into_iter().enumerate() {
        greeting[place] &= !hidden[index];
    }
    // MariaDB has more of them if the first one is off, and one sends many rows at once.
    const MANY_ROWS: u8 = 1 << 2;
    if greeting[lower] & 1 == 0 {
        greeting[upper + 2 + 1 + 6] &= !MANY_ROWS;
    }
}

/// mysql2 3.24 asks for them at login even if the server doesn't offer them, and then sends none.
fn without_attributes(login: &mut [u8]) {
    if let Some(features) = login.get_mut(HEADER..HEADER + 4) {
        features[3] &= !QUERY_ATTRIBUTES.to_le_bytes()[3];
    }
}

/// The one that the app signs in to.
fn database(login: &[u8]) -> Option<&[u8]> {
    let features = u32::from_le_bytes(login.get(..4)?.try_into().ok()?);
    if features & CONNECT_WITH_DATABASE == 0 {
        return None;
    }
    let mut rest = login.get(32..)?;
    let _user = until_zero(&mut rest)?;
    match features & LENGTH_IN_ONE_BYTE {
        0 => drop(until_zero(&mut rest)?),
        _ => drop(with_length(&mut rest)?),
    }
    until_zero(&mut rest)
}

fn until_zero<'a>(from: &mut &'a [u8]) -> Option<&'a [u8]> {
    let end = from.iter().position(|byte| *byte == 0)?;
    let text = &from[..end];
    *from = &from[end + 1..];
    Some(text)
}

fn read_commands(
    client: &TcpStream,
    server: &TcpStream,
    prepared: &Mutex<Prepared>,
    names: &Names,
    log: &Log,
) -> io::Result<()> {
    let mut told = Told::new(log);
    let mut is_new = true;
    let (mut from, mut to) = buffered(client, server);
    loop {
        let packet = read_next(&mut from, &mut to)?;
        let (header, body) = packet.split_at(HEADER);
        // A command always starts to count at 0. Others are part of a login or of a file.
        if header[3] == 0 && !body.is_empty() {
            let (command, body) = (body[0], &body[1..]);
            let sql = || names.without_copy(&String::from_utf8_lossy(body));
            let moment = log.sent();
            let is_original = match command {
                USE => body == names.original.as_bytes(),
                QUERY | PREPARE => {
                    let sql = sql::shape(&sql()).unwrap_or_default();
                    names.in_statement.is_match(&sql)
                }
                _ => false,
            };
            if is_original {
                let mut client = client;
                client.write_all(&refused(&names.original, 1))?;
                continue;
            }
            let mut prepared = prepared.lock().unwrap();
            is_new = match command {
                QUERY => is_new && SETUP.is_match(&sql()),
                EXECUTE => false,
                RESET | CHANGE_USER => true,
                _ => is_new,
            };
            match command {
                QUERY if is_new => told.set(&sql()),
                QUERY => told.add(moment, statement(sql(), Vec::new())),
                PREPARE => prepared.waiting.push_back(sql()),
                EXECUTE => {
                    if let Some((sql, values)) = prepared.execute(body) {
                        told.add(moment, statement(sql, values));
                    }
                }
                CLOSE => {
                    let number = body.try_into().map(u32::from_le_bytes);
                    prepared.ready.remove(&number.unwrap_or_default());
                }
                RESET | CHANGE_USER => told.reset(),
                _ => {}
            }
        }
        to.write_all(&packet)?;
    }
}

/// What drivers send on a new connection. An app can open another one at any request.
static SETUP: LazyLock<Regex> = LazyLock::new(|| {
    let value = r"(@@|(VERSION|DATABASE|CONNECTION_ID)\()";
    let setup = format!(r"(?i)^\s*((SET|SHOW)\s|SELECT\s+{value}|(COMMIT|ROLLBACK)\s*$)");
    Regex::new(&setup).unwrap()
});

const USE: u8 = 0x02;
const QUERY: u8 = 0x03;
const CHANGE_USER: u8 = 0x11;
const PREPARE: u8 = 0x16;
const EXECUTE: u8 = 0x17;
const CLOSE: u8 = 0x19;
const RESET: u8 = 0x1f;

fn statement(sql: String, parameters: Vec<String>) -> Statement {
    Statement {
        sql,
        parameters,
        ..Statement::default()
    }
}

fn read_answers(
    server: &TcpStream,
    client: &TcpStream,
    prepared: &Mutex<Prepared>,
    log: &Log,
) -> io::Result<()> {
    let (mut from, mut to) = buffered(server, client);
    loop {
        let packet = read_next(&mut from, &mut to)?;
        log.answered();
        // The first packet of an answer.
        if packet[3] == 1 {
            prepared.lock().unwrap().answered(&packet[HEADER..]);
        }
        to.write_all(&packet)?;
    }
}

impl Prepared {
    fn answered(&mut self, answer: &[u8]) {
        let Some(sql) = self.waiting.pop_front() else {
            return;
        };
        // 0, the number of the statement, its columns and its parameters. Or an error.
        if let [0, a, b, c, d, _, _, low, high, ..] = *answer {
            self.last = u32::from_le_bytes([a, b, c, d]);
            let ready = Ready {
                sql,
                parameters: u16::from_le_bytes([low, high]).into(),
                types: Vec::new(),
            };
            self.ready.insert(self.last, ready);
        }
    }

    /// The statement and its values.
    fn execute(&mut self, body: &[u8]) -> Option<(String, Vec<String>)> {
        /// The one that was prepared last, in MariaDB.
        const LAST: u32 = u32::MAX;
        let number = match u32::from_le_bytes(body.get(..4)?.try_into().ok()?) {
            LAST => self.last,
            number => number,
        };
        let ready = self.ready.get_mut(&number)?;
        // After the number come a byte of flags and four that are always the same.
        let values = values(body.get(9..)?, ready.parameters, &mut ready.types);
        Some((ready.sql.clone(), values.unwrap_or_default()))
    }
}

/// `None` if the message is cut short.
fn values(mut from: &[u8], count: usize, types: &mut Vec<u8>) -> Option<Vec<String>> {
    if count == 0 {
        return Some(Vec::new());
    }
    let empty = take(&mut from, count.div_ceil(8))?;
    if take(&mut from, 1)? == [1] {
        *types = take(&mut from, count * 2)?.to_vec();
    }
    (0..count)
        .map(|index| {
            let &[kind, sign] = types.get(index * 2..index * 2 + 2)? else {
                return None;
            };
            match empty[index / 8] >> (index % 8) & 1 {
                1 => Some("null".into()),
                _ => value(&mut from, kind, sign == 0),
            }
        })
        .collect()
}

fn value(from: &mut &[u8], kind: u8, is_signed: bool) -> Option<String> {
    let mut whole = |length| -> Option<String> {
        let bytes = take(from, length)?;
        let is_negative = is_signed && bytes[length - 1] & 0x80 != 0;
        let mut number = [if is_negative { 0xff } else { 0 }; 16];
        number[..length].copy_from_slice(bytes);
        Some(i128::from_le_bytes(number).to_string())
    };
    match kind {
        1 => whole(1),
        2 | 13 => whole(2),
        3 | 9 => whole(4),
        8 => whole(8),
        4 => Some(f32::from_le_bytes(take(from, 4)?.try_into().ok()?).to_string()),
        5 => Some(f64::from_le_bytes(take(from, 8)?.try_into().ok()?).to_string()),
        6 => Some("null".into()),
        7 | 10 | 12 => {
            let parts = with_length(from)?;
            let part = |index| parts.get(index).copied().unwrap_or_default();
            let year = u16::from_le_bytes([part(0), part(1)]);
            let mut text = format!("{year:04}-{:02}-{:02}", part(2), part(3));
            if kind != 10 {
                text += &format!(" {:02}:{:02}:{:02}", part(4), part(5), part(6));
            }
            if let Some(fraction) = parts.get(7..11) {
                let fraction = u32::from_le_bytes(fraction.try_into().ok()?);
                text += &format!(".{fraction:06}");
            }
            Some(text)
        }
        11 => {
            let parts = with_length(from)?;
            let part = |index| parts.get(index).copied().unwrap_or_default();
            let days = u32::from_le_bytes([part(1), part(2), part(3), part(4)]);
            let hours = days * 24 + u32::from(part(5));
            let sign = if part(0) == 1 { "-" } else { "" };
            Some(format!("{sign}{hours:02}:{:02}:{:02}", part(6), part(7)))
        }
        _ => with_length(from).map(text),
    }
}

fn take<'a>(from: &mut &'a [u8], length: usize) -> Option<&'a [u8]> {
    let (bytes, rest) = from.split_at_checked(length)?;
    *from = rest;
    Some(bytes)
}

/// The length is in the first byte, or in the ones after it.
fn with_length<'a>(from: &mut &'a [u8]) -> Option<&'a [u8]> {
    let more = match take(from, 1)?[0] {
        0xfc => 2,
        0xfd => 3,
        0xfe => 8,
        length => return take(from, length.into()),
    };
    let mut length = [0; 8];
    length[..more].copy_from_slice(take(from, more)?);
    take(from, usize::from_le_bytes(length))
}

/// Writes texts and placeholders as Postgres does. In MySQL a backslash escapes something in every
/// text, `"` is a quote too and a comment can start with `#`.
fn standard(sql: &str) -> String {
    static TOKENS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?xs)
            (?<name> `[^`]*`)
            | (?<comment> /\*.*?\*/ | --\s[^\n]* | \#[^\n]*)
            | '(?<text>(?:[^'\\]|''|\\.)*)'
            | "(?<double>(?:[^"\\]|""|\\.)*)"
            | \?
            "#,
        )
        .unwrap()
    });
    static ESCAPED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)\\(.)").unwrap());
    let mut placeholders = 0;
    let written = TOKENS.replace_all(sql, |found: &Captures| {
        let text = match (found.name("text"), found.name("double")) {
            (Some(text), _) => text.as_str().replace("''", "'"),
            (_, Some(text)) => text.as_str().replace("\"\"", "\""),
            _ if found.name("name").is_some() => return found[0].to_string(),
            _ if found.name("comment").is_some() => return " ".into(),
            _ => {
                placeholders += 1;
                return format!("${placeholders}");
            }
        };
        let text = ESCAPED.replace_all(&text, |found: &Captures| match &found[1] {
            "n" => "\n".to_string(),
            "r" => "\r".into(),
            "t" => "\t".into(),
            "0" => "\0".into(),
            other => other.into(),
        });
        format!("'{}'", text.replace('\'', "''"))
    });
    written.into_owned()
}

/// An error for the app, instead of the answer of the server.
fn refused(name: &str, position: u8) -> Vec<u8> {
    const UNKNOWN_ERROR: [u8; 2] = 1105_u16.to_le_bytes();
    let text = format!(
        "#HY000backend-checker: this names the database {name}, so it would use the original. Leave the \
         name out, or read it from the variable that has {{db_name}}"
    );
    let body = [&[0xff], &UNKNOWN_ERROR[..], text.as_bytes()].concat();
    let length = (body.len() as u32).to_le_bytes();
    [&length[..3], &[position], &body].concat()
}

/// With its header, which has the length and a number that counts up.
fn read_packet(from: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut packet = vec![0; HEADER];
    from.read_exact(&mut packet)?;
    let length = u32::from_le_bytes([packet[0], packet[1], packet[2], 0]) as usize;
    packet.resize(HEADER + length, 0);
    from.read_exact(&mut packet[HEADER..])?;
    Ok(packet)
}

/// Passes on the ones before it first if there's nothing to read yet.
fn read_next(from: &mut Reader, to: &mut Writer) -> io::Result<Vec<u8>> {
    if from.buffer().is_empty() {
        to.flush()?;
    }
    read_packet(from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_statements_as_postgres_does() {
        let sql = r#"SELECT `a?`, 'it\'s', "say ""no""" FROM b # why?
            WHERE id = ? AND c = ?"#;
        let written = standard(sql);
        assert_eq!(
            sql::shape(&written).unwrap(),
            "SELECT `a?`, ?, ? FROM b WHERE id = ? AND c = ?"
        );
        assert_eq!(
            sql::values(&written, &["1".into(), "x".into()]),
            [["it's"], ["say \"no\""], ["1"], ["x"]]
        );
    }

    #[test]
    fn reads_values() {
        let mut from = vec![0b1000, 1];
        from.extend([8, 0, 1, 0x80, 253, 0, 253, 0, 12, 0]);
        from.extend((-2_i64).to_le_bytes());
        from.push(200);
        from.extend(b"\x02hi");
        from.extend([7, 0xea, 7, 12, 28, 9, 5, 0]);
        let mut types = Vec::new();
        let expected = ["-2", "200", "hi", "null", "2026-12-28 09:05:00"];
        assert_eq!(values(&from, 5, &mut types).unwrap(), expected);
        // Without the types, as from the second time on.
        from.drain(2..12);
        from[1] = 0;
        assert_eq!(values(&from, 5, &mut types).unwrap(), expected);
        assert_eq!(values(&from[..9], 5, &mut types), None);
    }

    #[test]
    fn knows_what_a_driver_sends_first() {
        for sql in [
            "SELECT @@socket, @@max_allowed_packet",
            " SELECT  @@session.auto_increment_increment AS a",
            "SET NAMES utf8mb4",
            "SELECT VERSION()",
            "ROLLBACK",
        ] {
            assert!(SETUP.is_match(sql), "{sql}");
        }
        assert!(!SETUP.is_match("SELECT id FROM settings"));
    }

    #[test]
    fn finds_statements_that_use_the_original() {
        let names = Names::new("shop", "copy");
        let uses = |sql: &str| names.in_statement.is_match(sql);
        assert!(uses("SELECT id FROM `shop`.`notes`"));
        assert!(uses("update shop.notes SET a = ?"));
        assert!(uses("USE shop"));
        assert!(!uses("SELECT shop.id FROM shop WHERE shop.id = ?"));
        assert!(!uses("SELECT id FROM workshop.notes"));
    }
}
