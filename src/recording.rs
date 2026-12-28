use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write;

use serde_json::Value;

use crate::requests::{Session, uses_saved_value};
use crate::settings::{Request, Settings, User};

/// Shorter values, such as a duration, can be the same as part of a request by accident.
const SHORTEST_SAVED: usize = 6;

/// A request that went through the recorder, and the app's answer.
#[derive(PartialEq, Eq, Hash)]
pub struct Exchange {
    pub method: String,
    pub path: String,
    /// Names are in lower case.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub status: u16,
    pub answer_type: String,
    pub answer: String,
    pub set_cookies: Vec<String>,
}

impl Exchange {
    /// Files for the browser, pages that Next.js loads before anyone opens them, and the question
    /// a browser asks before a request to another origin.
    pub fn is_asset(&self) -> bool {
        self.method == "OPTIONS"
            || self.header("next-router-prefetch").is_some()
            || ["text/css", "javascript", "image/", "font/"]
                .iter()
                .any(|kind| self.answer_type.contains(kind))
    }

    fn cookies(&self) -> impl Iterator<Item = &str> {
        let header = self.header("cookie").unwrap_or_default();
        header
            .split(';')
            .map(str::trim)
            .filter(|pair| !pair.is_empty())
    }

    fn header(&self, name: &str) -> Option<&str> {
        let mut headers = self.headers.iter();
        headers
            .find(|(other, _)| other == name)
            .map(|(_, value)| value.as_str())
    }
}

/// Turns a recorded request into one for the settings, or says why that's not possible.
pub fn request(exchange: &Exchange) -> Result<Request, &'static str> {
    if exchange.header("next-action").is_some() {
        return Err("it's a server action, and its id changes with every build");
    }
    // Next.js adds `_rsc` at the end when a link is clicked, and gets only the new parts of the page.
    let path = match exchange.path.split_once("_rsc=") {
        Some((path, _)) => path.trim_end_matches(['?', '&']),
        None => &exchange.path,
    };
    let text = std::str::from_utf8(&exchange.body).map_err(|_| "its body isn't text")?;
    let kind = exchange.header("content-type").unwrap_or_default();
    let mut request = Request {
        send: format!("{} {}", exchange.method, path),
        user: None,
        // The rest is about the browser.
        headers: exchange
            .headers
            .iter()
            .filter(|(name, value)| {
                // Such as `application/vnd.api+json`. The plain one is sent anyway.
                let is_own_json = name == "content-type" && value.contains("+json");
                name == "authorization" || name.starts_with("x-") || is_own_json
            })
            .cloned()
            .collect(),
        body: None,
        form: None,
        files: BTreeMap::new(),
        save: BTreeMap::new(),
        messages: Vec::new(),
        // A server error isn't on purpose.
        status: Some(exchange.status).filter(|status| (400..500).contains(status)),
        repeat: 1,
    };
    if kind.starts_with("application/x-www-form-urlencoded") {
        let fields = form_fields(text);
        let count = fields.len();
        let form: BTreeMap<_, _> = fields.into_iter().collect();
        if form.len() < count {
            return Err("its form has the same field twice");
        }
        request.form = Some(form);
    } else if !text.is_empty() {
        if !kind.contains("json") {
            return Err("its body isn't JSON or a form");
        }
        request.body = Some(json_body(text));
    }
    let texts = [&request.send, text].into_iter();
    // A `{` in a form is encoded in the text.
    let form = request.form.iter().flat_map(BTreeMap::values);
    if texts
        .chain(form.chain(request.headers.values()).map(String::as_str))
        .any(uses_saved_value)
    {
        return Err("it contains a {name}, which stands for a saved value");
    }
    Ok(request)
}

/// `body` in the settings: parsed JSON, or the text when it's something else or a bare string.
fn json_body(text: &str) -> Value {
    match serde_json::from_str(text) {
        Ok(Value::String(_)) | Err(_) => Value::String(text.into()),
        Ok(value) => value,
    }
}

pub fn form_fields(text: &str) -> Vec<(String, String)> {
    let fields = text.split('&').filter(|field| !field.is_empty());
    fields
        .map(|field| field.split_once('=').unwrap_or((field, "")))
        .map(|(name, value)| (form_decode(name), form_decode(value)))
        .collect()
}

fn form_decode(text: &str) -> String {
    let mut bytes = Vec::new();
    let mut rest = text.as_bytes();
    while let [first, after @ ..] = rest {
        rest = after;
        let code = after
            .get(..2)
            .and_then(|code| u8::from_str_radix(std::str::from_utf8(code).ok()?, 16).ok());
        match (first, code) {
            (b'%', Some(code)) => {
                bytes.push(code);
                rest = &after[2..];
            }
            (b'+', _) => bytes.push(b' '),
            _ => bytes.push(*first),
        }
    }
    String::from_utf8_lossy(&bytes).into()
}

/// Gives every session cookie and every `Authorization` header a user, and returns the new users.
pub fn find_users(
    requests: &mut [Request],
    exchanges: &[&Exchange],
    settings: &Settings,
) -> BTreeMap<String, User> {
    let sent: HashSet<&str> = exchanges.iter().flat_map(|e| e.cookies()).collect();
    let mut users = BTreeMap::new();
    let mut new_user = |headers| {
        let name = (1..)
            .map(|number| format!("user{number}"))
            .find(|name| !settings.users.contains_key(name) && !users.contains_key(name))
            .unwrap();
        users.insert(name.clone(), User { headers });
        name
    };
    let mut by_cookie: HashMap<&str, String> = HashMap::new();
    let mut by_header: HashMap<String, String> = HashMap::new();
    for (request, exchange) in requests.iter_mut().zip(exchanges) {
        // Browsers also send the cookies of other apps on localhost, which nobody set here.
        let mut user = exchange.cookies().find_map(|c| by_cookie.get(c)).cloned();
        for cookie in &exchange.set_cookies {
            let cookie = cookie.split(';').next().unwrap_or_default().trim();
            if sent.contains(cookie) {
                let user = user.get_or_insert_with(|| new_user(BTreeMap::new()));
                by_cookie.insert(cookie, user.clone());
            }
        }
        // With cookies the header stays on the request, since the login comes before the token.
        if user.is_none()
            && let Some(header) = request.headers.remove("authorization")
        {
            let name = by_header.entry(header.clone()).or_insert_with(|| {
                new_user(BTreeMap::from([("authorization".to_string(), header)]))
            });
            user = Some(name.clone());
        }
        request.user = user;
    }
    users
}

/// Sends the requests again. A value that's different this time and is used by a later request
/// has to be saved from the answer. Returns the requests that got another status.
pub fn save_changing(
    requests: &mut [Request],
    exchanges: &[&Exchange],
    session: &mut Session,
) -> anyhow::Result<Vec<String>> {
    let mut different = Vec::new();
    let mut names: HashSet<String> = session.saved.keys().cloned().collect();
    for index in 0..requests.len() {
        let answer = session.send(&requests[index])?;
        let recorded = exchanges[index];
        if answer.status != Some(recorded.status) {
            different.push(format!(
                "{}: {} -> {}",
                requests[index].label(),
                recorded.status,
                answer.status()
            ));
        }
        let mut changing = Vec::new();
        if let (Ok(old), Ok(new)) = (
            serde_json::from_str(&recorded.answer),
            serde_json::from_str(&answer.body),
        ) {
            find_changing("", &old, &new, &mut changing);
        }
        for (path, old, new) in changing {
            let name = unused_name(&requests[index].send, &path, &names);
            let placeholder = format!("{{{name}}}");
            let mut used = false;
            let mut replace = |text: &mut String| {
                let replaced = replace_whole(text, &old, &placeholder);
                used |= replaced != *text;
                *text = replaced;
            };
            for request in &mut requests[index + 1..] {
                replace(&mut request.send);
                request.headers.values_mut().for_each(&mut replace);
                request
                    .form
                    .iter_mut()
                    .for_each(|form| form.values_mut().for_each(&mut replace));
                if let Some(body) = &mut request.body {
                    let mut text = body.as_str().map_or_else(|| body.to_string(), String::from);
                    replace(&mut text);
                    *body = json_body(&text);
                }
            }
            for user in session.users.values_mut() {
                user.headers.values_mut().for_each(&mut replace);
            }
            if used {
                requests[index].save.insert(name.clone(), path);
                session.saved.insert(name.clone(), new);
                names.insert(name);
            }
        }
    }
    Ok(different)
}

/// Collects the path, old value and new value of what differs between two answers.
fn find_changing(path: &str, old: &Value, new: &Value, found: &mut Vec<(String, String, String)>) {
    let inside = |name: &str| match path {
        "" => name.to_string(),
        _ => format!("{path}.{name}"),
    };
    match (old, new) {
        (Value::Object(old), Value::Object(new)) => {
            for (name, old) in old {
                if let Some(new) = new.get(name) {
                    find_changing(&inside(name), old, new, found);
                }
            }
        }
        (Value::Array(old), Value::Array(new)) => {
            for (index, (old, new)) in old.iter().zip(new).enumerate() {
                find_changing(&inside(&index.to_string()), old, new, found);
            }
        }
        (Value::String(_) | Value::Number(_), Value::String(_) | Value::Number(_)) => {
            let text = |value: &Value| {
                value
                    .as_str()
                    .map_or_else(|| value.to_string(), String::from)
            };
            let (old, new) = (text(old), text(new));
            if old != new && old.len() >= SHORTEST_SAVED && !path.is_empty() {
                found.push((path.into(), old, new));
            }
        }
        _ => {}
    }
}

/// `user.token` becomes `user_token`, and a plain `id` from `POST /notes` becomes `notes_id`. A
/// value in a plain list, such as `["a1", "b2"]`, gets the name from the request alone. A number is
/// added if the name is taken.
fn unused_name(send: &str, path: &str, names: &HashSet<String>) -> String {
    let mut parts: Vec<_> = path
        .split('.')
        .filter(|part| part.parse::<usize>().is_err())
        .collect();
    if parts.is_empty() || parts == ["id"] {
        let folders = send
            .split('?')
            .next()
            .unwrap_or_default()
            .split('/')
            .skip(1);
        let last = folders
            .filter(|part| !part.is_empty() && !part.contains('{'))
            .last()
            .unwrap_or("value");
        parts.insert(0, last);
    }
    let name = parts
        .join("_")
        .replace(|c: char| !c.is_ascii_alphanumeric(), "_");
    let numbered = (2..).map(|number| format!("{name}{number}"));
    std::iter::once(name.clone())
        .chain(numbered)
        .find(|name| !names.contains(name))
        .unwrap()
}

/// Replaces `old` where it isn't part of a longer word or number.
fn replace_whole(text: &str, old: &str, new: &str) -> String {
    let mut replaced = String::new();
    let mut end = 0;
    for (start, _) in text.match_indices(old) {
        let before = text[..start].chars().next_back();
        let after = text[start + old.len()..].chars().next();
        if before.into_iter().chain(after).any(char::is_alphanumeric) {
            continue;
        }
        replaced += &text[end..start];
        replaced += new;
        end = start + old.len();
    }
    replaced + &text[end..]
}

pub fn to_toml(users: &BTreeMap<String, User>, requests: &[Request]) -> String {
    let mut text = String::new();
    for (name, user) in users {
        let headers = toml::Value::from(user.headers.clone());
        writeln!(text, "[users.{name}]\nheaders = {headers}\n").unwrap();
    }
    for request in requests {
        let mut line = |name: &str, value: toml::Value| writeln!(text, "{name} = {value}").unwrap();
        line("[[request]]\nsend", request.send.clone().into());
        if let Some(user) = &request.user {
            line("as", user.clone().into());
        }
        if !request.headers.is_empty() {
            line("headers", request.headers.clone().into());
        }
        if let Some(body) = &request.body {
            // TOML has no null and would drop the field.
            let value = toml::Value::try_from(body)
                .ok()
                .filter(|value| serde_json::to_value(value).ok().as_ref() == Some(body));
            line("body", value.unwrap_or_else(|| body.to_string().into()));
        }
        if let Some(form) = &request.form {
            line("form", form.clone().into());
        }
        if !request.save.is_empty() {
            line("save", request.save.clone().into());
        }
        if let Some(status) = request.status {
            line("status", i64::from(status).into());
        }
        text.push('\n');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exchange(kind: &str, body: &str) -> Exchange {
        Exchange {
            method: "POST".into(),
            path: "/notes?tag=a".into(),
            headers: vec![("content-type".into(), kind.into())],
            body: body.into(),
            status: 200,
            answer_type: String::new(),
            answer: String::new(),
            set_cookies: Vec::new(),
        }
    }

    #[test]
    fn writes_bodies_that_load_as_the_same_request() {
        #[derive(serde::Deserialize)]
        struct Requests {
            request: Vec<Request>,
        }
        let bodies = [
            r#"{"tags":["a","it's \"b\""],"title":"x"}"#,
            r#"{"title":null}"#,
            r#""only text""#,
        ];
        for body in bodies {
            let recorded = request(&exchange("application/json", body)).unwrap();
            let text = to_toml(&BTreeMap::new(), &[recorded]);
            let loaded: Requests = toml::from_str(&text).unwrap();
            let loaded = loaded.request[0].body.as_ref().unwrap();
            let sent = loaded
                .as_str()
                .map_or_else(|| loaded.to_string(), String::from);
            assert_eq!(sent, body);
        }
    }

    #[test]
    fn names_a_value_after_its_place() {
        let name = |send, path| unused_name(send, path, &HashSet::from(["ids".to_string()]));
        assert_eq!(name("POST /users/login", "user.token"), "user_token");
        assert_eq!(name("POST /notes?tag=a", "id"), "notes_id");
        assert_eq!(name("GET /ids", "0"), "ids2");
        assert_eq!(name("GET /", "0"), "value");
    }

    #[test]
    fn reads_forms_and_leaves_out_what_it_cannot_send() {
        let form = exchange("application/x-www-form-urlencoded", "name=ria+%26+co&x=");
        let form = request(&form).unwrap().form.unwrap();
        assert_eq!(form["name"], "ria & co");
        assert_eq!(form["x"], "");
        assert!(request(&exchange("multipart/form-data; boundary=x", "--x")).is_err());
        assert!(request(&exchange("application/json", r#"{"text":"Hi {name}"}"#)).is_err());
        let form = exchange("application/x-www-form-urlencoded", "text=Hi+%7Bname%7D");
        assert!(request(&form).is_err());
        let own_json = request(&exchange("application/vnd.api+json", "{}")).unwrap();
        assert_eq!(own_json.headers["content-type"], "application/vnd.api+json");
    }
}
