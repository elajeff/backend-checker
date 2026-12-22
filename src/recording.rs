use std::collections::BTreeMap;
use std::fmt::Write;

use serde_json::Value;

use crate::requests::uses_saved_value;
use crate::settings::Request;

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
}

impl Exchange {
    /// Files for the browser, and the question it asks before a request to another origin.
    pub fn is_asset(&self) -> bool {
        self.method == "OPTIONS"
            || ["text/css", "javascript", "image/", "font/"]
                .iter()
                .any(|kind| self.answer_type.contains(kind))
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
    let text = std::str::from_utf8(&exchange.body).map_err(|_| "its body isn't text")?;
    let kind = exchange.header("content-type").unwrap_or_default();
    let mut request = Request {
        send: format!("{} {}", exchange.method, exchange.path),
        user: None,
        // The rest is about the browser.
        headers: exchange
            .headers
            .iter()
            .filter(|(name, _)| name == "authorization" || name.starts_with("x-"))
            .cloned()
            .collect(),
        body: None,
        form: None,
        save: BTreeMap::new(),
        repeat: 1,
    };
    if kind.starts_with("application/x-www-form-urlencoded") {
        let pairs: Vec<_> = text.split('&').filter(|pair| !pair.is_empty()).collect();
        let form: BTreeMap<_, _> = pairs
            .iter()
            .map(|pair| pair.split_once('=').unwrap_or((pair, "")))
            .map(|(name, value)| (form_decode(name), form_decode(value)))
            .collect();
        if form.len() < pairs.len() {
            return Err("its form has the same field twice");
        }
        request.form = Some(form);
    } else if !text.is_empty() {
        if !kind.contains("json") {
            return Err("its body isn't JSON or a form");
        }
        request.body = Some(json_body(text));
    }
    let texts = [&request.send, text];
    if texts
        .into_iter()
        .chain(request.headers.values().map(String::as_str))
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

pub fn to_toml(requests: &[Request]) -> String {
    let mut text = String::new();
    for request in requests {
        let mut line = |name: &str, value: toml::Value| writeln!(text, "{name} = {value}").unwrap();
        line("[[request]]\nsend", request.send.clone().into());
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
            let text = to_toml(&[recorded]);
            let loaded: Requests = toml::from_str(&text).unwrap();
            let loaded = loaded.request[0].body.as_ref().unwrap();
            let sent = loaded
                .as_str()
                .map_or_else(|| loaded.to_string(), String::from);
            assert_eq!(sent, body);
        }
    }

    #[test]
    fn reads_forms_and_leaves_out_what_it_cannot_send() {
        let form = exchange("application/x-www-form-urlencoded", "name=ria+%26+co&x=");
        let form = request(&form).unwrap().form.unwrap();
        assert_eq!(form["name"], "ria & co");
        assert_eq!(form["x"], "");
        assert!(request(&exchange("multipart/form-data; boundary=x", "--x")).is_err());
        assert!(request(&exchange("application/json", r#"{"text":"Hi {name}"}"#)).is_err());
    }
}
