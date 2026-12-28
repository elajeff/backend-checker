//! What an app writes to Redis, compared like the calls it sends.

use std::collections::HashSet;

use serde_json::{Map, Value, json};

use crate::log::{Kind, Statement};
use crate::redis::OWNER;
use crate::values;

/// Commands that change something under the key that comes next. What a worker takes out of a queue
/// isn't here, since that only depends on when it looks.
const WRITES: [&str; 47] = [
    "APPEND",
    "DECR",
    "DECRBY",
    "DEL",
    "EXPIRE",
    "EXPIREAT",
    "GETDEL",
    "GETSET",
    "HDEL",
    "HINCRBY",
    "HINCRBYFLOAT",
    "HMSET",
    "HSET",
    "HSETNX",
    "INCR",
    "INCRBY",
    "INCRBYFLOAT",
    "JSON.SET",
    "LPUSH",
    "LPUSHX",
    "LREM",
    "LSET",
    "LTRIM",
    "MSET",
    "PERSIST",
    "PEXPIRE",
    "PEXPIREAT",
    "PSETEX",
    "PUBLISH",
    "RENAME",
    "RPUSH",
    "RPUSHX",
    "SADD",
    "SET",
    "SETBIT",
    "SETEX",
    "SETNX",
    "SETRANGE",
    "SREM",
    "UNLINK",
    "XADD",
    "XDEL",
    "ZADD",
    "ZINCRBY",
    "ZREM",
    "ZREMRANGEBYRANK",
    "ZREMRANGEBYSCORE",
];

/// Keys that Celery and RQ use for themselves.
const BOOKKEEPING: [&str; 4] = ["_kombu.", "celery-task-meta-", "rq:", "unacked"];

/// Reads the lines that Redis prints for `MONITOR`. It lists every command, also the ones inside a
/// script, which is how BullMQ adds a job.
pub struct Monitor {
    /// What a check writes first into a database that it takes.
    owner: String,
    /// The databases where that was seen. Before it, the check only empties them.
    taken: HashSet<usize>,
    /// How the keys of BullMQ's queues start. The default is there before the first job.
    queues: HashSet<String>,
    /// Jobs that are tried again would fail once more each time.
    failed: HashSet<String>,
}

impl Monitor {
    pub fn new(owner: &str) -> Self {
        Self {
            owner: owner.into(),
            taken: HashSet::new(),
            queues: ["bull:".into()].into(),
            failed: HashSet::new(),
        }
    }

    /// `line` is such as `1798443395.741851 [3 lua] "SET" "price" "100"`. Returns nothing for a
    /// command that only reads, or that's for another database than `is_own` takes.
    pub fn statements(&mut self, line: &str, is_own: impl Fn(usize) -> bool) -> Vec<Statement> {
        let number = line.split_once('[').and_then(|(_, rest)| {
            let number = rest.split(' ').next()?;
            number.parse().ok()
        });
        let command = line.split_once("] ").map(|(_, command)| parts(command));
        let (Some(number), Some(command)) = (number, command) else {
            return Vec::new();
        };
        if let [name, key, owner, ..] = &command[..]
            && name == b"SET"
            && key == OWNER.as_bytes()
        {
            // Another version can try to take the same one, and fails.
            if owner == self.owner.as_bytes() {
                self.taken.insert(number);
            }
            return Vec::new();
        }
        if !self.taken.contains(&number) || !is_own(number) {
            return Vec::new();
        }
        let Some((name, arguments)) = command.split_first() else {
            return Vec::new();
        };
        let name = String::from_utf8_lossy(name).to_uppercase();
        if name == "FLUSHDB" {
            return vec![statement("Redis FLUSHDB".into(), Map::new())];
        }
        let Some((key, arguments)) = arguments.split_first() else {
            return Vec::new();
        };
        if !WRITES.contains(&&*name) {
            return Vec::new();
        }
        let key = String::from_utf8_lossy(key).into_owned();
        if let Some(job) = self.job(&name, &key, arguments) {
            return job.into_iter().collect();
        }
        if name == "DEL" || name == "UNLINK" {
            let others = arguments.iter().map(|key| String::from_utf8_lossy(key));
            let keys = std::iter::once(key.as_str().into()).chain(others);
            return keys.map(|key| write(&name, &key, &[])).collect();
        }
        vec![write(&name, &key, arguments)]
    }

    /// `None` if it has nothing to do with a queue, and `Some(None)` if a queue only uses it for
    /// itself.
    fn job(&mut self, name: &str, key: &str, arguments: &[Vec<u8>]) -> Option<Option<Statement>> {
        let fields = match name {
            "HSET" | "HMSET" => pairs(arguments),
            _ => Map::new(),
        };
        let text = |name: &str| fields.get(name).and_then(Value::as_str);
        // BullMQ.
        if let (Some(job), Some(data), Some(options)) =
            (text("name"), fields.get("data"), fields.get("opts"))
        {
            let queue = &key[..key.rfind(':')? + 1];
            self.queues.insert(queue.into());
            let sent = json!({ "data": data, "options": options });
            return Some(Some(added(queue_name(queue), job, sent)));
        }
        if self.queues.iter().any(|queue| key.starts_with(queue)) {
            let Some(reason) = text("failedReason") else {
                return Some(None);
            };
            let queue = &key[..key.rfind(':')? + 1];
            return Some(self.failure(key, queue_name(queue), reason));
        }
        // RQ. The data is a pickle, but it describes the call in Python too.
        if let (Some(call), Some(queue)) = (text("description"), text("origin"))
            && key.starts_with("rq:job:")
        {
            let job = call.split('(').next().unwrap_or(call);
            return Some(Some(added(queue, job, json!({ "call": call }))));
        }
        if key.starts_with("celery-task-meta-") {
            let result = arguments.last().map(|result| value(result))?;
            if result["status"] == "FAILURE" {
                let error = &result["result"];
                let kind = error["exc_type"].as_str().unwrap_or_default();
                let reason = format!("{kind} {}", error["exc_message"]);
                return Some(self.failure(key, "Celery", &reason));
            }
        }
        if name == "LPUSH"
            && let Some(message) = arguments.first().map(|message| value(message))
            && let Some(job) = message["headers"]["task"].as_str()
        {
            let body = message["body"].as_str().and_then(values::decode);
            let body: Value = serde_json::from_str(&body.unwrap_or_default()).unwrap_or_default();
            let sent = json!({ "args": body[0], "kwargs": body[1] });
            // A priority comes after these two characters.
            let queue = key.split('\u{6}').next().unwrap_or(key);
            return Some(Some(added(queue, job, sent)));
        }
        let is_own = BOOKKEEPING.iter().any(|start| key.starts_with(start));
        (is_own || key.contains(".celeryev") || key.contains(".pidbox")).then_some(None)
    }

    fn failure(&mut self, job: &str, queue: &str, reason: &str) -> Option<Statement> {
        let reason = values::masked(reason.lines().next().unwrap_or_default());
        let is_first = self.failed.insert(job.into());
        is_first.then(|| statement(format!("failed job in {queue}: {reason}"), Map::new()))
    }
}

/// `bull:emails:` belongs to the queue `emails`.
fn queue_name(start: &str) -> &str {
    let start = start.trim_end_matches(':');
    start.split_once(':').map_or(start, |(_, name)| name)
}

fn added(queue: &str, job: &str, sent: Value) -> Statement {
    let Value::Object(sent) = sent else {
        unreachable!()
    };
    statement(format!("job {queue}/{job}"), sent)
}

fn statement(sql: String, sent: Map<String, Value>) -> Statement {
    Statement {
        sql,
        parameters: vec![Value::Object(sent).to_string()],
        kind: Kind::Passed,
    }
}

fn write(name: &str, key: &str, arguments: &[Vec<u8>]) -> Statement {
    let mut sent = match (name, arguments) {
        ("HSET" | "HMSET", _) => pairs(arguments),
        ("SETEX" | "PSETEX", [expires, content]) => Map::from_iter([
            ("value".into(), value(content)),
            ("expires".into(), value(expires)),
        ]),
        ("SET", [content, options @ ..]) if !options.is_empty() => Map::from_iter([
            ("value".into(), value(content)),
            ("options".into(), text(&options.join(&b' ')).into()),
        ]),
        (_, []) => Map::new(),
        (_, [only]) => Map::from_iter([("value".into(), value(only))]),
        _ => {
            let values = arguments.iter().map(|part| value(part)).collect();
            Map::from_iter([("values".into(), Value::Array(values))])
        }
    };
    let place = place(key);
    if place != key {
        sent.insert("key".into(), key.into());
    }
    statement(format!("Redis {name} {place}"), sent)
}

/// The key with a `*` for ids, so writes that only differ in those go together.
fn place(key: &str) -> String {
    let is_id = |part: &str| {
        let has = |is: fn(&u8) -> bool| part.as_bytes().iter().any(is);
        let is_random = part.len() >= 16
            && has(u8::is_ascii_digit)
            && (has(u8::is_ascii_uppercase) && has(u8::is_ascii_lowercase)
                || part.bytes().all(|byte| byte.is_ascii_alphanumeric()));
        is_random || !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
    };
    let masked = values::masked(key);
    let parts = masked.split_inclusive([':', '.', '/', '|']);
    let parts = parts.map(|part| {
        let name = part.trim_end_matches([':', '.', '/', '|']);
        match is_id(name) {
            true => part.replacen(name, "*", 1),
            false => part.into(),
        }
    });
    parts.collect()
}

fn pairs(arguments: &[Vec<u8>]) -> Map<String, Value> {
    let pairs = arguments.as_chunks::<2>().0;
    pairs
        .iter()
        .map(|[name, content]| (text(name), value(content)))
        .collect()
}

/// Lists and objects are compared by field. A number stays a text, since `1.0` isn't `1.00`.
fn value(bytes: &[u8]) -> Value {
    let text = text(bytes);
    match serde_json::from_str(&text) {
        Ok(value @ (Value::Array(_) | Value::Object(_))) => value,
        _ => text.into(),
    }
}

fn text(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.into(),
        Err(_) => values::summary(bytes),
    }
}

/// The quoted parts of a command.
fn parts(command: &str) -> Vec<Vec<u8>> {
    let mut parts = Vec::new();
    let mut bytes = command.bytes();
    while bytes.by_ref().any(|byte| byte == b'"') {
        let mut part = Vec::new();
        while let Some(byte) = bytes.next().filter(|byte| *byte != b'"') {
            part.push(match byte {
                b'\\' => match bytes.next().unwrap_or_default() {
                    b'n' => b'\n',
                    b'r' => b'\r',
                    b't' => b'\t',
                    b'a' => 7,
                    b'b' => 8,
                    b'x' => {
                        let mut digit = || (bytes.next()? as char).to_digit(16);
                        let (high, low) = (digit().unwrap_or(0), digit().unwrap_or(0));
                        (high * 16 + low) as u8
                    }
                    other => other,
                },
                other => other,
            });
        }
        parts.push(part);
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(lines: &[&str]) -> Vec<String> {
        let mut monitor = Monitor::new("me");
        let taken = r#"1.5 [3 127.0.0.1:5] "SET" "backend-checker" "me" "NX""#;
        assert!(monitor.statements(taken, |_| true).is_empty());
        let by_other = taken.replace("me", "you");
        assert!(monitor.statements(&by_other, |_| true).is_empty());
        let statements = lines
            .iter()
            .flat_map(|line| monitor.statements(line, |number| number == 3));
        statements
            .map(|done| format!("{} {}", done.sql, done.parameters[0]))
            .collect()
    }

    #[test]
    fn lists_what_is_written() {
        let found = read(&[
            r#"1.5 [3 127.0.0.1:5] "GET" "price""#,
            r#"1.5 [4 127.0.0.1:5] "SET" "price" "1""#,
            r#"1.5 [3 127.0.0.1:5] "set" "note:7" "{\"text\":\"a\\nb \xc3\xa9\"}" "EX" "60""#,
            r#"1.5 [3 lua] "DEL" "a" "sess:V1StGXR8_Z5jdHi6B-myT""#,
        ]);
        assert_eq!(
            found,
            [
                r#"Redis SET note:* {"value":{"text":"a\nb é"},"options":"EX 60","key":"note:7"}"#,
                "Redis DEL a {}",
                r#"Redis DEL sess:* {"key":"sess:V1StGXR8_Z5jdHi6B-myT"}"#,
            ]
        );
    }

    #[test]
    fn names_the_jobs_of_queues() {
        let found = read(&[
            // BullMQ 6
            r#"1.5 [3 lua] "INCR" "bull:emails:id""#,
            r#"1.5 [3 lua] "HMSET" "bull:emails:1" "name" "welcome" "data" "{\"to\":\"ria\"}" "opts" "{\"delay\":0}" "timestamp" "1798443395725""#,
            r#"1.5 [3 lua] "HMSET" "bull:emails:1" "failedReason" "no mail" "stacktrace" "[]""#,
            r#"1.5 [3 lua] "HMSET" "bull:emails:1" "failedReason" "no mail" "stacktrace" "[]""#,
            // Celery 5.7
            r#"1.5 [3 127.0.0.1:5] "SADD" "_kombu.binding.celery" "celery""#,
            r#"1.5 [3 127.0.0.1:5] "LPUSH" "celery" "{\"body\": \"W1s0XSwgeyJ5IjogNX0sIHt9XQ==\", \"headers\": {\"task\": \"tasks.add\"}}""#,
            // RQ 3.1
            r#"1.5 [3 127.0.0.1:5] "HSET" "rq:job:1" "data" "x\x9ck" "origin" "default" "description" "tasks.add(3, y=9)""#,
            r#"1.5 [3 127.0.0.1:5] "RPUSH" "rq:queue:default" "1""#,
        ]);
        assert_eq!(
            found,
            [
                r#"job emails/welcome {"data":{"to":"ria"},"options":{"delay":0}}"#,
                "failed job in emails: no mail {}",
                r#"job celery/tasks.add {"args":[4],"kwargs":{"y":5}}"#,
                r#"job default/tasks.add {"call":"tasks.add(3, y=9)"}"#,
            ]
        );
    }
}
