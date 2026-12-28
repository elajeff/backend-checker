use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::Value;
use tungstenite::client::IntoClientRequest;
use ureq::config::ConfigBuilder;
use ureq::http::{self, HeaderMap, HeaderName};
use ureq::typestate::AgentScope;

use crate::compare;
use crate::log::Log;
use crate::settings::{Request, User};
use crate::socket::{self, Socket};

/// Always the same, so both versions get the same bytes.
const BOUNDARY: &str = "backend-checker-7d1f0a6c";
const UPLOAD: &str = "multipart/form-data; boundary=backend-checker-7d1f0a6c";

/// Headers that follow from the body or the connection.
const NOT_COMPARED: [&str; 7] = [
    "connection",
    "content-length",
    "date",
    "etag",
    "keep-alive",
    "sec-websocket-accept",
    "transfer-encoding",
];

#[derive(Clone, Default)]
pub struct Answer {
    /// `None` when the connection broke or timed out.
    pub status: Option<u16>,
    /// Name and value, without the ones in `NOT_COMPARED`.
    pub headers: Vec<(String, String)>,
    pub body: String,
    /// Names from `save` that weren't in the answer.
    pub not_saved: Vec<String>,
    /// Names in the request that an earlier answer should have had.
    pub made_up: Vec<String>,
}

impl Answer {
    pub fn is_failed(&self) -> bool {
        self.status.is_none_or(|status| status >= 400)
    }

    /// The start of the answer in one line, since error pages have a lot of short ones.
    pub fn start(&self) -> String {
        let words: Vec<_> = self.body.split_whitespace().collect();
        compare::cut(&words.join(" "))
    }

    pub fn status(&self) -> String {
        match self.status {
            Some(status) => status.to_string(),
            None => "no answer".into(),
        }
    }
}

/// Settings for a client that returns every answer as it is, errors and redirects too.
pub fn passing_on(longest: Duration) -> ConfigBuilder<AgentScope> {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .timeout_global(Some(longest))
        .allow_non_standard_methods(true)
}

/// Sends the requests of one run and remembers cookies and saved values between them.
pub struct Session {
    url: String,
    pub users: BTreeMap<String, User>,
    agent: ureq::Agent,
    pub saved: HashMap<String, String>,
    not_saved: BTreeSet<String>,
    /// What's different for each version, such as its folder, and what to write in the answers
    /// instead.
    pub own: Vec<(String, &'static str)>,
    seconds: u64,
    /// How many requests got no answer in that time.
    pub unanswered: usize,
    /// By user. Requests without one share theirs.
    cookies: HashMap<Option<String>, BTreeMap<String, String>>,
    log: Log,
    /// By the request that opened them.
    sockets: HashMap<String, Socket>,
}

impl Session {
    pub fn new(url: String, users: BTreeMap<String, User>, seconds: u64, log: Log) -> Self {
        let agent = passing_on(Duration::from_secs(seconds)).build().into();
        Self {
            url,
            users,
            agent,
            saved: HashMap::new(),
            not_saved: BTreeSet::new(),
            own: Vec::new(),
            seconds,
            unanswered: 0,
            cookies: HashMap::new(),
            log,
            sockets: HashMap::new(),
        }
    }

    pub fn get(&self, path: &str) -> Result<String> {
        let mut response = self.agent.get(format!("{}{path}", self.url)).call()?;
        Ok(response.body_mut().read_to_string()?)
    }

    pub fn send(&mut self, request: &Request) -> Result<Answer> {
        let (method, path) = request
            .send
            .split_once(' ')
            .with_context(|| format!("`{}` needs a method and a path", request.send))?;
        if request.is_socket() {
            return self.open_socket(request, path);
        }
        let mut builder = http::Request::builder().method(method).uri(format!(
            "{}{}",
            self.url,
            self.fill(path)?
        ));
        for (name, value) in self.headers(request)? {
            builder = builder.header(name, value);
        }
        let response = match self.body(request, method)? {
            Some(body) => self.agent.run(builder.body(body)?),
            None => self.agent.run(builder.body(())?),
        };
        let mut answer = match response {
            Ok(mut response) => {
                self.keep_cookies(request, response.headers());
                let headers = compared(response.headers());
                // Without a limit of its own ureq stops after 10 MB.
                let body = response.body_mut().with_config().limit(u64::MAX);
                match body.read_to_vec() {
                    Ok(body) => Answer {
                        status: Some(response.status().as_u16()),
                        headers,
                        body: String::from_utf8_lossy(&body).into(),
                        ..Answer::default()
                    },
                    Err(error) => broken(error.to_string()),
                }
            }
            Err(ureq::Error::Io(error)) => broken(error.to_string()),
            Err(ureq::Error::Timeout(_)) => {
                self.unanswered += 1;
                broken(format!("no answer within {} seconds", self.seconds))
            }
            Err(error) => {
                return Err(error).with_context(|| format!("can't send {}", request.send));
            }
        };
        answer.made_up = self.made_up(request);
        self.save(request, &mut answer);
        if answer.body.contains("/_next/static/") {
            answer.body = without_build(&answer.body);
        }
        let hide = self.hide();
        answer.body = hide(&answer.body);
        for (_, value) in &mut answer.headers {
            *value = hide(value);
        }
        Ok(answer)
    }

    /// Error messages and links can contain the port and the folder, which differ between the
    /// versions.
    fn hide(&self) -> impl Fn(&str) -> String + Send + 'static {
        let port = format!(":{}", self.url.rsplit(':').next().unwrap_or_default());
        let own = self.own.clone();
        move |text| {
            let text = text.replace(&port, ":{port}");
            own.iter()
                .fold(text, |text, (own, place)| text.replace(own, place))
        }
    }

    /// The answer is the one to the request for a connection. If there's one already, it's used
    /// again.
    fn open_socket(&mut self, request: &Request, path: &str) -> Result<Answer> {
        let made_up = self.made_up(request);
        let label = request.label();
        let answer = |status, headers| Answer {
            status: Some(status),
            headers,
            made_up: made_up.clone(),
            ..Answer::default()
        };
        if self.sockets.get(&label).is_some_and(Socket::is_open) {
            return Ok(answer(101, Vec::new()));
        }
        let mut path = self.fill(path)?;
        let mut login = None;
        if let Some(complete) = socket::socket_io_path(&path) {
            path = complete;
            let sent = request.body.as_ref().map(as_sent);
            login = Some(self.fill(&sent.unwrap_or_default())?);
        }
        let url = self.url.replacen("http", "ws", 1) + &path;
        let mut opening = url.as_str().into_client_request()?;
        // Some apps only take connections from their own pages.
        opening.headers_mut().insert("origin", self.url.parse()?);
        for (name, value) in self.headers(request)? {
            let name = HeaderName::try_from(name)?;
            opening.headers_mut().insert(name, value.parse()?);
        }
        let longest = Duration::from_secs(self.seconds);
        let hide = self.hide();
        match socket::open(opening, login, longest, label.clone(), &self.log, hide) {
            Ok((socket, response)) => {
                self.keep_cookies(request, response.headers());
                self.sockets.insert(label, socket);
                Ok(answer(101, compared(response.headers())))
            }
            Err(tungstenite::Error::Http(response)) => {
                let status = response.status().as_u16();
                Ok(answer(status, compared(response.headers())))
            }
            Err(tungstenite::Error::Io(error)) if is_timeout(&error) => {
                self.unanswered += 1;
                Ok(broken(format!("no answer within {} seconds", self.seconds)))
            }
            Err(error) => Ok(broken(error.to_string())),
        }
    }

    /// Goes to the connection that this request opened, if the app let it in.
    pub fn send_message(&mut self, request: &Request, message: &Value) -> Result<()> {
        let message = self.fill(&as_sent(message))?;
        if let Some(socket) = self.sockets.get_mut(&request.label()) {
            socket.send(message)?;
        }
        Ok(())
    }

    /// The ones of the user, of the request and what follows from its body, with saved values.
    fn headers(&self, request: &Request) -> Result<Vec<(String, String)>> {
        let user = request.user.as_ref().and_then(|name| self.users.get(name));
        let own = user.iter().flat_map(|user| &user.headers);
        let mut headers = own
            .chain(&request.headers)
            .map(|(name, value)| Ok((name.clone(), self.fill(value)?)))
            .collect::<Result<Vec<_>>>()?;
        let cookies = self.cookies.get(&request.user).into_iter().flatten();
        let cookies: Vec<_> = cookies
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        if !cookies.is_empty() {
            headers.push(("cookie".into(), cookies.join("; ")));
        }
        let has_kind = headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("content-type"));
        let kind = match (&request.body, &request.form) {
            _ if has_kind => None,
            _ if !request.files.is_empty() => Some(UPLOAD),
            (Some(_), _) => Some("application/json"),
            (None, Some(_)) => Some("application/x-www-form-urlencoded"),
            (None, None) => None,
        };
        headers.extend(kind.map(|kind| ("content-type".into(), kind.into())));
        Ok(headers)
    }

    fn body(&self, request: &Request, method: &str) -> Result<Option<Vec<u8>>> {
        if !request.files.is_empty() {
            return self.upload(request).map(Some);
        }
        if let Some(body) = &request.body {
            return Ok(Some(self.fill(&as_sent(body))?.into()));
        }
        if let Some(form) = &request.form {
            let fields: Vec<_> = form
                .iter()
                .map(|(name, value)| Ok((name, self.fill(value)?)))
                .collect::<Result<_>>()?;
            return Ok(Some(form_encode(&fields).into()));
        }
        // Without an empty one ureq sends these chunked, which some servers don't read.
        let needs_body = ["POST", "PUT", "PATCH"].contains(&method);
        Ok(needs_body.then(Vec::new))
    }

    /// The files and fields as a browser sends them: https://www.rfc-editor.org/rfc/rfc7578
    fn upload(&self, request: &Request) -> Result<Vec<u8>> {
        let mut body = Vec::new();
        let mut add = |about: String, content: &[u8]| {
            let head = format!("--{BOUNDARY}\r\ncontent-disposition: form-data; {about}\r\n\r\n");
            body.extend([head.as_bytes(), content, b"\r\n"].concat());
        };
        for (name, value) in request.form.iter().flatten() {
            add(format!("name=\"{name}\""), self.fill(value)?.as_bytes());
        }
        for (name, file) in &request.files {
            let content =
                fs::read(file).with_context(|| format!("can't read {}", file.display()))?;
            let file_name = file.file_name().unwrap_or_default().display();
            let kind = kind_of_file(file);
            let about =
                format!("name=\"{name}\"; filename=\"{file_name}\"\r\ncontent-type: {kind}");
            add(about, &content);
        }
        body.extend(format!("--{BOUNDARY}--\r\n").as_bytes());
        Ok(body)
    }

    /// The names in the request that weren't in the answers so far.
    fn made_up(&self, request: &Request) -> Vec<String> {
        let user = request.user.as_ref().and_then(|name| self.users.get(name));
        let headers = user.iter().flat_map(|user| user.headers.values());
        let form = request.form.iter().flat_map(|form| form.values());
        let mut texts: Vec<_> = headers
            .chain(form)
            .chain(request.headers.values())
            .cloned()
            .collect();
        texts.push(request.send.clone());
        let sent = request.body.iter().chain(&request.messages);
        texts.extend(sent.map(|sent| sent.to_string()));
        let is_used = |name: &&String| {
            texts
                .iter()
                .any(|text| text.contains(&format!("{{{name}}}")))
        };
        self.not_saved.iter().filter(is_used).cloned().collect()
    }

    fn save(&mut self, request: &Request, answer: &mut Answer) {
        let body: Value = serde_json::from_str(&answer.body).unwrap_or_default();
        for (name, path) in &request.save {
            let found = body.pointer(&format!("/{}", path.replace('.', "/")));
            self.not_saved.remove(name);
            let value = match found {
                Some(Value::String(text)) => text.clone(),
                Some(value) if !value.is_null() => value.to_string(),
                _ => {
                    answer.not_saved.push(name.clone());
                    self.not_saved.insert(name.clone());
                    // Later requests still go out, so a changed version can be compared to the end.
                    format!("missing-{name}")
                }
            };
            self.saved.insert(name.clone(), value);
        }
    }

    fn keep_cookies(&mut self, request: &Request, headers: &HeaderMap) {
        let jar = self.cookies.entry(request.user.clone()).or_default();
        for header in headers.get_all("set-cookie") {
            let text = String::from_utf8_lossy(header.as_bytes());
            let pair = text.split(';').next().unwrap_or_default();
            if let Some((name, value)) = pair.split_once('=') {
                jar.insert(name.trim().to_string(), value.trim().to_string());
            }
        }
    }

    /// Replaces `{name}` with the value saved under that name.
    fn fill(&self, text: &str) -> Result<String> {
        let mut filled = String::new();
        let mut rest = text;
        while let Some(start) = rest.find('{') {
            filled.push_str(&rest[..start]);
            rest = &rest[start..];
            let Some(name) = saved_name(rest) else {
                filled.push('{');
                rest = &rest[1..];
                continue;
            };
            match self.saved.get(name) {
                Some(value) => filled.push_str(value),
                None => bail!("{{{name}}} is used in `{text}` before a request saves it"),
            }
            rest = &rest[name.len() + 2..];
        }
        filled.push_str(rest);
        Ok(filled)
    }
}

/// A string is sent as it is, for JSON that TOML can't write, such as null.
fn as_sent(content: &Value) -> String {
    content
        .as_str()
        .map_or_else(|| content.to_string(), String::from)
}

/// The name in a text that starts with `{name}`.
fn saved_name(text: &str) -> Option<&str> {
    let (name, _) = text.strip_prefix('{')?.split_once('}')?;
    let valid = |c: char| c.is_ascii_alphanumeric() || c == '_';
    (!name.is_empty() && name.chars().all(valid)).then_some(name)
}

pub fn uses_saved_value(text: &str) -> bool {
    text.match_indices('{')
        .any(|(start, _)| saved_name(&text[start..]).is_some())
}

fn compared(headers: &HeaderMap) -> Vec<(String, String)> {
    let kept = headers
        .iter()
        .filter(|(name, _)| !NOT_COMPARED.contains(&name.as_str()));
    kept.map(|(name, value)| {
        let value = String::from_utf8_lossy(value.as_bytes()).into_owned();
        (name.to_string(), value)
    })
    .collect()
}

/// A page from Next.js without what each build numbers and names anew: the scripts, the links to
/// files and the ids of forms. The scripts repeat the page for the browser.
fn without_build(page: &str) -> String {
    static BUILD: LazyLock<Regex> = LazyLock::new(|| {
        let parts = r#"(?s)<script\b.*?</script>|<link\b[^>]*>|<input[^>]* name="\$ACTION_[^>]*>"#;
        Regex::new(parts).unwrap()
    });
    BUILD.replace_all(page, "").into_owned()
}

/// The name depends on the system.
fn is_timeout(error: &io::Error) -> bool {
    [ErrorKind::TimedOut, ErrorKind::WouldBlock].contains(&error.kind())
}

fn broken(reason: String) -> Answer {
    Answer {
        body: reason,
        ..Answer::default()
    }
}

pub fn percent_encode(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' => {
                char::from(byte).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

/// Some apps only take certain kinds.
fn kind_of_file(file: &Path) -> &'static str {
    let ending = file.extension().unwrap_or_default().to_ascii_lowercase();
    match ending.to_str().unwrap_or_default() {
        "csv" => "text/csv",
        "gif" => "image/gif",
        "jpeg" | "jpg" => "image/jpeg",
        "json" => "application/json",
        "mp3" => "audio/mpeg",
        "mp4" => "video/mp4",
        "pdf" => "application/pdf",
        "png" => "image/png",
        "svg" => "image/svg+xml",
        "txt" => "text/plain",
        "webp" => "image/webp",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

fn form_encode(fields: &[(&String, String)]) -> String {
    let pairs: Vec<_> = fields
        .iter()
        .map(|(name, value)| format!("{}={}", percent_encode(name), percent_encode(value)))
        .collect();
    pairs.join("&")
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use super::*;

    #[test]
    fn shows_an_error_page_in_one_line() {
        let answer = Answer {
            body: "<!doctype html>\n<html>\n  <title>Not Found</title>\n".into(),
            ..Answer::default()
        };
        let line = "<!doctype html> <html> <title>Not Found</title>";
        assert_eq!(answer.start(), line);
    }

    #[test]
    fn leaves_out_what_a_next_build_names_anew() {
        let page = |file: &str, action: &str, name: &str| {
            let page = format!(
                r#"<link rel="stylesheet" href="/_next/static/chunks/{file}.css"/><form>
                <input type="hidden" name="$ACTION_ID_{action}"/><input name="name"/></form>
                <p>{name}</p><script>self.__next_f.push([1,"9:I[86678]"])</script>"#
            );
            without_build(&page)
        };
        assert_eq!(page("0a22", "7f23", "Ria"), page("4cdd", "7f0e", "Ria"));
        assert_ne!(page("0a22", "7f23", "Ria"), page("0a22", "7f23", "Ola"));
        assert!(page("0a22", "7f23", "Ria").contains(r#"<input name="name"/>"#));
    }

    #[test]
    fn fills_saved_values_and_leaves_json_alone() {
        let mut session = Session::new(String::new(), BTreeMap::new(), 30, Log::default());
        session.saved.insert("item".into(), "7".into());
        assert_eq!(session.fill("/items/{item}/x").unwrap(), "/items/7/x");
        assert_eq!(
            session.fill(r#"{"id":{"a":"{item}"}}"#).unwrap(),
            r#"{"id":{"a":"7"}}"#
        );
        assert!(session.fill("/items/{other}").is_err());
    }

    #[test]
    fn reads_an_answer_of_more_than_10_mb() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.local_addr().unwrap());
        let length = 11 * 1024 * 1024;
        std::thread::spawn(move || {
            let mut client = server.accept().unwrap().0;
            let _ = client.read(&mut [0; 1024]).unwrap();
            write!(
                client,
                "HTTP/1.1 200 OK\r\ncontent-length: {length}\r\n\r\n"
            )
            .unwrap();
            client.write_all(&vec![b'a'; length]).unwrap();
        });
        let mut session = Session::new(url, BTreeMap::new(), 30, Log::default());
        let request = toml::from_str("send = 'GET /'").unwrap();
        assert_eq!(session.send(&request).unwrap().body.len(), length);
    }

    #[test]
    fn sends_the_type_from_the_settings() {
        let session = Session::new(String::new(), BTreeMap::new(), 30, Log::default());
        let types = |headers: &str| {
            let request = format!("send = 'PATCH /a'\nbody = {{}}\nheaders = {{ {headers} }}");
            let headers = session.headers(&toml::from_str(&request).unwrap());
            let headers = headers.unwrap().into_iter();
            headers.map(|(_, value)| value).collect::<Vec<_>>()
        };
        assert_eq!(types(""), ["application/json"]);
        let own = "application/merge-patch+json";
        assert_eq!(types(&format!("Content-Type = '{own}'")), [own]);
    }
}
