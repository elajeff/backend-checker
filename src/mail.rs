//! Takes emails like a mail server and doesn't send them.

use std::io::{self, BufRead, BufReader, Read, Write};

use mailparse::{DispositionType, MailHeaderMap, ParsedMail};
use serde_json::{Value, json};

use crate::log::{Kind, Log, Statement, Transaction};

/// How a connection ended.
#[derive(PartialEq)]
pub enum End {
    Closed,
    /// The app goes on with an encrypted one.
    Encrypt,
}

/// Call this again after `End::Encrypt`, without the greeting. `offers` are the extensions the app
/// can use, such as `STARTTLS`.
pub fn receive(
    client: impl Read + Write,
    offers: &[&str],
    greets: bool,
    log: &Log,
) -> io::Result<End> {
    let mut client = BufReader::new(client);
    if greets {
        reply(&mut client, "220 backend-checker")?;
    }
    let mut to = Vec::new();
    loop {
        let line = line(&mut client)?;
        let text = String::from_utf8_lossy(&line);
        let mut words = text.trim().splitn(3, ' ');
        let mut word = || words.next().unwrap_or_default().to_uppercase();
        match (word().as_str(), word().as_str()) {
            ("EHLO", _) => {
                let offers: String = offers
                    .iter()
                    .map(|name| format!("250-{name}\r\n"))
                    .collect();
                let rest = "250-8BITMIME\r\n250 SMTPUTF8";
                reply(
                    &mut client,
                    &format!("250-backend-checker\r\n{offers}{rest}"),
                )?;
            }
            ("STARTTLS", _) => {
                reply(&mut client, "220 go on")?;
                return Ok(End::Encrypt);
            }
            // Any login will do. What isn't in the first line is asked for.
            ("AUTH", kind) => {
                let given = text.split_whitespace().skip(2).count();
                let needed = if kind == "LOGIN" { 2 } else { 1 };
                // `Username:` and `Password:`
                let questions = ["334 VXNlcm5hbWU6", "334 UGFzc3dvcmQ6"];
                let questions = if needed == 1 {
                    &["334 "]
                } else {
                    &questions[..]
                };
                for question in questions.iter().skip(given) {
                    reply(&mut client, question)?;
                    self::line(&mut client)?;
                }
                reply(&mut client, "235 welcome")?;
            }
            ("RCPT", _) => {
                to.push(address(&text));
                reply(&mut client, "250 ok")?;
            }
            ("DATA", _) => {
                reply(&mut client, "354 go on")?;
                let email = email(&mut client)?;
                let parameters = vec![contents(&email, &std::mem::take(&mut to)).to_string()];
                log.add([Transaction {
                    moment: log.sent(),
                    statements: vec![Statement {
                        sql: "an email".into(),
                        parameters,
                        kind: Kind::Held,
                    }],
                }]);
                reply(&mut client, "250 ok")?;
                log.answered();
            }
            ("RSET", _) => {
                to.clear();
                reply(&mut client, "250 ok")?;
            }
            ("QUIT", _) => {
                reply(&mut client, "221 bye")?;
                return Ok(End::Closed);
            }
            ("HELO" | "MAIL" | "NOOP", _) => reply(&mut client, "250 ok")?,
            _ => reply(&mut client, "502 unknown")?,
        }
    }
}

fn reply(client: &mut BufReader<impl Read + Write>, text: &str) -> io::Result<()> {
    let client = client.get_mut();
    client.write_all(format!("{text}\r\n").as_bytes())?;
    client.flush()
}

fn line(client: &mut impl BufRead) -> io::Result<Vec<u8>> {
    let mut line = Vec::new();
    match client.read_until(b'\n', &mut line)? {
        0 => Err(io::ErrorKind::UnexpectedEof.into()),
        _ => Ok(line),
    }
}

/// Up to the line that's only a dot. Lines that start with one got another one in front.
fn email(client: &mut impl BufRead) -> io::Result<Vec<u8>> {
    let mut email = Vec::new();
    loop {
        let line = line(client)?;
        match line.strip_prefix(b".") {
            Some(b"\r\n" | b"\n") => return Ok(email),
            Some(rest) => email.extend(rest),
            None => email.extend(line),
        }
    }
}

/// From `RCPT TO:<ria@example.com>`.
fn address(line: &str) -> String {
    let start = line.split_once('<').map_or(line, |(_, rest)| rest);
    start.split('>').next().unwrap_or_default().trim().into()
}

/// `to` can have more addresses than the email itself says.
fn contents(email: &[u8], to: &[String]) -> Value {
    let Ok(email) = mailparse::parse_mail(email) else {
        return json!({ "to": to, "body": String::from_utf8_lossy(email) });
    };
    let header = |name| email.headers.get_first_value(name);
    let mut found = json!({ "from": header("From"), "to": to, "subject": header("Subject") });
    let mut files = Vec::new();
    for part in email.parts().filter(|part| part.subparts.is_empty()) {
        match file_name(part) {
            Some(name) => {
                let size = part.get_body_raw().unwrap_or_default().len();
                files.push(format!("{name}, {size} bytes"));
            }
            None => {
                let name = part.ctype.mimetype.trim_start_matches("text/");
                let name = name.replace("plain", "text");
                // In lines, so a random link in one of them doesn't hide the others.
                let text = part.get_body().unwrap_or_default();
                let lines = text.lines().map(Value::from);
                match found[&name].as_array_mut() {
                    Some(before) => before.extend(lines),
                    None => found[name] = lines.collect(),
                }
            }
        }
    }
    if !files.is_empty() {
        found["files"] = json!(files);
    }
    found
}

fn file_name(part: &ParsedMail) -> Option<String> {
    let disposition = part.get_content_disposition();
    let name = disposition.params.get("filename");
    let name = name.or(part.ctype.params.get("name")).cloned();
    let is_file = disposition.disposition == DispositionType::Attachment;
    name.or(is_file.then(|| "a file".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_every_part_of_the_text() {
        let email = "Content-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\n\r\nHi Ria\r\n--x\r\n\r\nBye\r\n--x--\r\n";
        let found = contents(email.as_bytes(), &[]);
        assert_eq!(found["text"], json!(["Hi Ria", "Bye"]));
    }
}
