use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::Value;
use ureq::http::{self, HeaderMap};

use crate::settings::{Request, User};

/// Headers that follow from the body or the connection.
const NOT_COMPARED: [&str; 6] = [
    "connection",
    "content-length",
    "date",
    "etag",
    "keep-alive",
    "transfer-encoding",
];

#[derive(Default)]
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
    pub fn status(&self) -> String {
        match self.status {
            Some(status) => status.to_string(),
            None => "no answer".into(),
        }
    }
}

/// Sends the requests of one run and remembers cookies and saved values between them.
pub struct Session {
    url: String,
    pub users: BTreeMap<String, User>,
    agent: ureq::Agent,
    pub saved: HashMap<String, String>,
    not_saved: BTreeSet<String>,
    /// Folders to leave out of the answers, since each version runs in another one.
    pub folders: Vec<String>,
    seconds: u64,
    /// How many requests got no answer in that time.
    pub unanswered: usize,
    cookies: HashMap<String, BTreeMap<String, String>>,
}

impl Session {
    pub fn new(url: String, users: BTreeMap<String, User>, seconds: u64) -> Self {
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(seconds)))
            .allow_non_standard_methods(true)
            .build()
            .into();
        Self {
            url,
            users,
            agent,
            saved: HashMap::new(),
            not_saved: BTreeSet::new(),
            folders: Vec::new(),
            seconds,
            unanswered: 0,
            cookies: HashMap::new(),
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
        let user = request.user.clone().unwrap_or_default();
        let mut builder = http::Request::builder().method(method).uri(format!(
            "{}{}",
            self.url,
            self.fill(path)?
        ));

        if let Some(user) = self.users.get(&user) {
            for (name, value) in &user.headers {
                builder = builder.header(name, self.fill(value)?);
            }
        }
        for (name, value) in &request.headers {
            builder = builder.header(name, self.fill(value)?);
        }
        if let Some(cookies) = self
            .cookies
            .get(&user)
            .filter(|cookies| !cookies.is_empty())
        {
            let pairs: Vec<_> = cookies
                .iter()
                .map(|(name, value)| format!("{name}={value}"))
                .collect();
            builder = builder.header("cookie", pairs.join("; "));
        }

        let response = if let Some(body) = &request.body {
            // A string is sent as it is, for JSON that TOML can't write, such as null.
            let text = body.as_str().map_or_else(|| body.to_string(), String::from);
            let body = self.fill(&text)?;
            self.agent.run(
                builder
                    .header("content-type", "application/json")
                    .body(body)?,
            )
        } else if let Some(form) = &request.form {
            let fields: Vec<_> = form
                .iter()
                .map(|(name, value)| Ok((name, self.fill(value)?)))
                .collect::<Result<_>>()?;
            let body = form_encode(&fields);
            self.agent.run(
                builder
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(body)?,
            )
        } else if ["POST", "PUT", "PATCH"].contains(&method) {
            // Without this ureq sends them chunked, which some servers don't read.
            self.agent.run(builder.body("")?)
        } else {
            self.agent.run(builder.body(())?)
        };

        let mut answer = match response {
            Ok(mut response) => {
                self.keep_cookies(&user, response.headers());
                let headers = compared(response.headers());
                match response.body_mut().read_to_vec() {
                    Ok(body) => Answer {
                        status: Some(response.status().as_u16()),
                        headers,
                        body: String::from_utf8_lossy(&body).into(),
                        not_saved: Vec::new(),
                        made_up: Vec::new(),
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
        // Error messages and links can contain the port and the folder, which differ between the
        // versions.
        let port = self.url.rsplit(':').next().unwrap_or_default();
        let hide = |text: &mut String| {
            *text = text.replace(&format!(":{port}"), ":{port}");
            for folder in &self.folders {
                *text = text.replace(folder, "{folder}");
            }
        };
        hide(&mut answer.body);
        answer.headers.iter_mut().for_each(|(_, value)| hide(value));
        Ok(answer)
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
        texts.extend(request.body.as_ref().map(|body| body.to_string()));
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

    fn keep_cookies(&mut self, user: &str, headers: &HeaderMap) {
        let jar = self.cookies.entry(user.to_string()).or_default();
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

fn broken(reason: String) -> Answer {
    Answer {
        status: None,
        headers: Vec::new(),
        body: reason,
        not_saved: Vec::new(),
        made_up: Vec::new(),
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

fn form_encode(fields: &[(&String, String)]) -> String {
    let pairs: Vec<_> = fields
        .iter()
        .map(|(name, value)| format!("{}={}", percent_encode(name), percent_encode(value)))
        .collect();
    pairs.join("&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_saved_values_and_leaves_json_alone() {
        let mut session = Session::new(String::new(), BTreeMap::new(), 30);
        session.saved.insert("item".into(), "7".into());
        assert_eq!(session.fill("/items/{item}/x").unwrap(), "/items/7/x");
        assert_eq!(
            session.fill(r#"{"id":{"a":"{item}"}}"#).unwrap(),
            r#"{"id":{"a":"7"}}"#
        );
        assert!(session.fill("/items/{other}").is_err());
    }
}
