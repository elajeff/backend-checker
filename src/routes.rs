//! Writes the first requests from the app's OpenAPI description. Each one is sent to a copy first, and
//! only the ones that work are kept. Two users sign up, and the second one tries what belongs to the
//! first.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::app::RunningApp;
use crate::checkout;
use crate::edits::Lines;
use crate::endpoints::prefix;
use crate::recording;
use crate::requests::{Answer, Session, percent_encode};
use crate::run::Version;
use crate::settings::{Request, Settings, User};

const USERS: [&str; 2] = ["ria", "ola"];
/// Long enough and with every kind of character, since many apps ask for that.
const PASSWORD: &str = "Example-pass-1";
/// Part of a longer description can point back to itself.
const DEEPEST: usize = 6;

/// One method of one path.
struct Route<'a> {
    method: String,
    path: String,
    about: &'a Value,
}

/// What was written, and the routes that need something else.
pub struct Written {
    pub users: BTreeMap<String, User>,
    pub requests: Vec<Request>,
    /// Such as `POST /orders: 422 {"error": "no such product"}`.
    pub left_out: Vec<String>,
}

struct Writer<'a> {
    openapi: &'a Value,
    session: &'a mut Session,
    written: Written,
    /// The saved name of each parameter, by the path up to it, such as `/notes/{id}`.
    known: BTreeMap<String, String>,
    names: BTreeSet<String>,
    /// Goes into texts, so an update has something to change.
    word: &'static str,
}

/// Adds requests to the settings file, for the routes in the app's OpenAPI description. Returns how
/// many.
pub fn add_requests(config: &Path) -> Result<usize> {
    let settings = Settings::load(config)?;
    if !settings.requests.is_empty() {
        bail!("{} has requests already", config.display());
    }
    let path = settings.app.openapi.as_ref().context(
        "there's no `openapi` in [app], the path where the app describes its routes. Without one, \
         record some requests with `backend-checker record <port>`, or ask your AI to write them",
    )?;
    let folder = settings.folder(config)?;
    let _lock = checkout::lock(&folder)?;
    RunningApp::build(&settings.app, &folder, None)?;
    let database = settings.open_database(&folder)?;
    let mut version = Version::start(&settings, database.as_ref(), &folder, "new", &Lines::new())?;
    let openapi = version.session.get(path)?;
    let openapi = serde_json::from_str(&openapi).context("the OpenAPI answer isn't JSON")?;
    let written = write(&openapi, &mut version.session)?;
    drop(version);
    if written.requests.is_empty() {
        println!("None of the routes answered without an error.");
        return Ok(0);
    }
    let text = fs::read_to_string(config)? + "\n" + &written.to_toml();
    toml::from_str::<Settings>(&text).context("can't write these requests")?;
    fs::write(config, text)?;
    written.show(config);
    Ok(written.requests.len())
}

impl Written {
    pub fn to_toml(&self) -> String {
        recording::to_toml(&self.users, &self.requests)
    }

    pub fn show(&self, config: &Path) {
        let users = match self.users.is_empty() {
            true => "without signing in".to_string(),
            false => format!("for {} and {}", USERS[0], USERS[1]),
        };
        let (count, config) = (self.requests.len(), config.display());
        println!("Wrote {count} requests to {config}, {users}.");
        if !self.left_out.is_empty() {
            println!("These routes need something that their description doesn't say:");
            for line in &self.left_out {
                println!("  {line}");
            }
        }
    }
}

pub fn write(openapi: &Value, session: &mut Session) -> Result<Written> {
    let routes = routes(openapi).context("the OpenAPI answer has no paths")?;
    let mut writer = Writer {
        openapi,
        session,
        written: Written {
            users: BTreeMap::new(),
            requests: Vec::new(),
            left_out: Vec::new(),
        },
        known: BTreeMap::new(),
        names: BTreeSet::new(),
        word: "example",
    };
    let used = writer.sign_in(&routes)?;
    let others = routes.iter().enumerate();
    let others = others.filter(|(index, route)| !used.contains(index) && !is_about_accounts(route));
    let mut others: Vec<_> = others.map(|(_, route)| route).collect();
    // First what creates something, from the outside in, and at the end what deletes it, from the
    // inside out.
    others.sort_by_key(|route| {
        let depth = route.path.matches('/').count() as i32;
        match route.method.as_str() {
            "POST" => (0, depth),
            "GET" => (1, depth),
            "DELETE" => (3, -depth),
            _ => (2, depth),
        }
    });
    for route in others {
        writer.add(route)?;
    }
    Ok(writer.written)
}

fn routes(openapi: &Value) -> Option<Vec<Route<'_>>> {
    let prefix = prefix(openapi);
    let mut routes = Vec::new();
    for (path, methods) in openapi["paths"].as_object()? {
        for method in ["post", "get", "put", "patch", "delete"] {
            let about = &methods[method];
            if about.is_null() {
                continue;
            }
            routes.push(Route {
                method: method.to_uppercase(),
                path: format!("{prefix}{path}"),
                about,
            });
        }
    }
    Some(routes)
}

/// Signing out or changing the password would get in the way of the later requests.
fn is_about_accounts(route: &Route) -> bool {
    let path = route.path.to_lowercase();
    let words = [
        "logout", "signout", "sign-out", "password", "refresh", "revoke", "webhook",
    ];
    words.iter().any(|word| path.contains(word))
        || route.method == "DELETE" && (path.ends_with("/me") || path.contains("token"))
}

impl<'a> Writer<'a> {
    /// Finds the routes to sign up and to log in, and returns which ones they were.
    fn sign_in(&mut self, routes: &[Route<'a>]) -> Result<Vec<usize>> {
        let posts = || {
            routes
                .iter()
                .enumerate()
                .filter(|(_, route)| route.method == "POST")
        };
        let words = |route: &Route<'a>, words: &[&str]| {
            let path = route.path.to_lowercase();
            words.iter().any(|word| path.contains(word))
        };
        let mut used = Vec::new();
        let mut signed_up = Map::new();
        let sign_ups = posts().filter(|(_, route)| {
            let fields = self.fields(route);
            words(
                route,
                &[
                    "signup", "sign-up", "sign_up", "register", "users", "accounts",
                ],
            ) && fields
                .iter()
                .any(|name| name.to_lowercase().contains("password"))
        });
        // `/users/signup` before `/users`, which mostly is for admins.
        let mut sign_ups: Vec<_> = sign_ups.collect();
        sign_ups.sort_by_key(|(_, route)| {
            words(route, &["users", "accounts"]) && !words(route, &["sign", "register"])
        });
        for (index, route) in sign_ups {
            let mut requests = Vec::new();
            for user in USERS {
                let Some(request) = self.request(route, user, None) else {
                    break;
                };
                if !works(&self.session.send(&request)?) {
                    break;
                }
                requests.push(request);
            }
            if requests.len() == USERS.len() {
                signed_up = content(&requests[0]);
                self.written.requests.extend(requests);
                used.push(index);
                break;
            }
        }
        let logins = posts().filter(|(index, route)| {
            !used.contains(index)
                && words(
                    route,
                    &[
                        "login", "signin", "sign-in", "sign_in", "token", "auth", "session",
                    ],
                )
                && !words(route, &["refresh", "logout", "test"])
        });
        for (index, route) in logins.collect::<Vec<_>>() {
            let mut requests = Vec::new();
            for user in USERS {
                let Some(mut request) = self.request(route, user, Some(&signed_up)) else {
                    break;
                };
                if self.uses_basic(route) {
                    let name = signed_up.get("username").or(signed_up.get("email"));
                    let name = for_user(name.and_then(Value::as_str).unwrap_or(USERS[0]), user);
                    let login = base64(format!("{name}:{PASSWORD}").as_bytes());
                    request
                        .headers
                        .insert("Authorization".into(), format!("Basic {login}"));
                }
                // It can also answer with a cookie, and then the session keeps it for this user.
                request.user = Some(user.into());
                self.session.users.insert(
                    user.into(),
                    User {
                        headers: BTreeMap::new(),
                    },
                );
                let answer = self.session.send(&request)?;
                if !works(&answer) {
                    break;
                }
                let body = serde_json::from_str(&answer.body).unwrap_or_default();
                if let Some((path, token)) = find_token("", &body) {
                    let name = format!("{user}_token");
                    self.session.saved.insert(name.clone(), token);
                    request.save.insert(name.clone(), path);
                    let header = ("Authorization".to_string(), format!("Bearer {{{name}}}"));
                    let user = self.session.users.get_mut(user).unwrap();
                    user.headers = BTreeMap::from([header]);
                    // The header needs the token, and this request gets it.
                    request.user = None;
                }
                requests.push(request);
            }
            if requests.len() == USERS.len() {
                self.written.requests.extend(requests);
                let users = USERS.map(|user| (user.to_string(), self.session.users[user].clone()));
                self.written.users = users.into();
                used.push(index);
                break;
            }
            for user in USERS {
                self.session.users.remove(user);
            }
        }
        Ok(used)
    }

    /// Sends it as the first user and as the second one, and keeps what works.
    fn add(&mut self, route: &Route<'a>) -> Result<()> {
        let users: Vec<_> = match self.written.users.is_empty() {
            true => vec![None],
            false => USERS.map(Some).to_vec(),
        };
        // The second user goes first, since the first one may change or delete it.
        let is_first_last = matches!(route.method.as_str(), "PUT" | "PATCH" | "DELETE");
        let users: Vec<_> = match is_first_last {
            true => users.into_iter().rev().collect(),
            false => users,
        };
        // Only the first one creates things.
        let users = users.into_iter().filter(|user| {
            route.method != "POST" || *user != Some(USERS[1]) || route.path.contains('{')
        });
        self.word = if is_first_last { "changed" } else { "example" };
        let mut refused = None;
        for user in users.collect::<Vec<_>>() {
            let Some(mut request) = self.request(route, user.unwrap_or(USERS[0]), None) else {
                let missing = format!(
                    "{} {}: nothing to put into the path",
                    route.method, route.path
                );
                self.written.left_out.push(missing);
                return Ok(());
            };
            request.user = user.map(String::from);
            let answer = self.session.send(&request)?;
            let is_owner = user != Some(USERS[1]);
            match answer.status {
                Some(200..=399) => {
                    if is_owner {
                        self.learn(route, &mut request, &answer);
                    }
                    self.written.requests.push(request);
                }
                Some(status @ (401 | 403 | 404)) if !is_owner => {
                    request.status = Some(status);
                    refused = Some(request.label());
                    self.written.requests.push(request);
                }
                _ if is_owner => {
                    let answer = format!("{} {}", answer.status(), answer.start());
                    let line = format!("{} {}: {answer}", route.method, route.path);
                    self.written.left_out.push(line);
                    // It would say the same whatever the second user sends.
                    if let Some(refused) = refused.take() {
                        self.written
                            .requests
                            .retain(|request| request.label() != refused);
                    }
                    return Ok(());
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Saves the id of what was created, or of the first item in a list.
    fn learn(&mut self, route: &Route<'a>, request: &mut Request, answer: &Answer) {
        if !matches!(request.send.split(' ').next(), Some("GET" | "POST")) {
            return;
        }
        let body: Value = serde_json::from_str(&answer.body).unwrap_or_default();
        let path = route.path.trim_end_matches('/');
        // The user who's signed in is one of the users.
        let path = path.strip_suffix("/me").unwrap_or(path);
        let inside = format!("{path}/{{");
        let resource = path.rsplit('/').next().unwrap_or("item");
        let paths = self.openapi["paths"].as_object().into_iter().flatten();
        let prefix = prefix(self.openapi);
        let mut parameters = BTreeSet::new();
        for (path, _) in paths {
            let path = format!("{prefix}{path}");
            if let Some(rest) = path.strip_prefix(&inside)
                && let Some((name, _)) = rest.split_once('}')
            {
                parameters.insert(name.to_string());
            }
        }
        for parameter in parameters {
            let place = format!("{inside}{parameter}}}");
            if self.known.contains_key(&place) {
                continue;
            }
            let Some((path, value)) = find_id(&body, &parameter) else {
                continue;
            };
            let name = self.unused(&singular(resource));
            self.session.saved.insert(name.clone(), value);
            request.save.insert(name.clone(), path);
            self.known.insert(place, name);
        }
    }

    fn unused(&mut self, name: &str) -> String {
        let name = name
            .replace(|c: char| !c.is_ascii_alphanumeric(), "_")
            .to_lowercase();
        let numbered = (2..).map(|number| format!("{name}{number}"));
        let mut names = std::iter::once(name.clone()).chain(numbered);
        let name = names.find(|name| !self.names.contains(name)).unwrap();
        self.names.insert(name.clone());
        name
    }

    /// None if something in the path isn't known.
    fn request(
        &self,
        route: &Route<'a>,
        user: &str,
        known: Option<&Map<String, Value>>,
    ) -> Option<Request> {
        let mut path = String::new();
        let mut place = String::new();
        for part in route.path.split_inclusive('/') {
            place += part;
            if !part.starts_with('{') {
                path += part;
                continue;
            }
            let name = self.known.get(place.trim_end_matches('/'))?;
            path += &format!("{{{name}}}");
            path += if part.ends_with('/') { "/" } else { "" };
        }
        let parameters = route.about["parameters"].as_array().into_iter().flatten();
        let parameters = parameters.map(|parameter| self.resolve(parameter));
        let needed = parameters
            .filter(|parameter| parameter["in"] == "query" && parameter["required"] == true);
        let query: Vec<_> = needed
            .filter_map(|parameter| {
                let name = parameter["name"].as_str()?;
                let value = self.example(name, &parameter["schema"], user, 0);
                let value = value
                    .as_str()
                    .map_or_else(|| value.to_string(), String::from);
                Some(format!("{name}={}", percent_encode(&value)))
            })
            .collect();
        if !query.is_empty() {
            path += &format!("?{}", query.join("&"));
        }
        let (kind, schema) = self.body(route);
        let mut body = schema.map(|schema| self.example("", schema, user, 0));
        if let (Some(Value::Object(fields)), Some(known)) = (&mut body, known) {
            for (name, value) in fields.iter_mut() {
                // OAuth's form calls it `username`, whatever the app signs people up with.
                let other = if name == "username" { "email" } else { name };
                if let Some(Value::String(known)) = known.get(name).or(known.get(other)) {
                    *value = for_user(known, user).into();
                }
            }
        }
        let form = match (&body, kind) {
            (Some(Value::Object(fields)), "form") => {
                let text = |value: &Value| {
                    value
                        .as_str()
                        .map_or_else(|| value.to_string(), String::from)
                };
                Some(
                    fields
                        .iter()
                        .map(|(name, value)| (name.clone(), text(value)))
                        .collect(),
                )
            }
            _ => None,
        };
        Some(Request {
            send: format!("{} {path}", route.method),
            user: None,
            headers: BTreeMap::new(),
            body: body.filter(|_| form.is_none()),
            form,
            files: BTreeMap::new(),
            save: BTreeMap::new(),
            messages: Vec::new(),
            status: None,
            repeat: 1,
        })
    }

    /// The names of the fields a route takes.
    fn fields(&self, route: &Route<'a>) -> Vec<String> {
        let schema = self.body(route).1;
        let body = schema.map(|schema| self.example("", schema, USERS[0], 0));
        let fields = body
            .as_ref()
            .and_then(Value::as_object)
            .into_iter()
            .flatten();
        fields.map(|(name, _)| name.clone()).collect()
    }

    fn body(&self, route: &Route<'a>) -> (&'static str, Option<&'a Value>) {
        let content = &self.resolve(&route.about["requestBody"])["content"];
        let kinds = [
            ("json", "application/json"),
            ("form", "application/x-www-form-urlencoded"),
        ];
        let mut kinds = kinds
            .into_iter()
            .map(|(kind, name)| (kind, &content[name]["schema"]));
        let found = kinds.find(|(_, schema)| !schema.is_null());
        found.map_or(("json", None), |(kind, schema)| (kind, Some(schema)))
    }

    fn uses_basic(&self, route: &Route<'a>) -> bool {
        let security = route
            .about
            .get("security")
            .unwrap_or(&self.openapi["security"]);
        let names = security.as_array().into_iter().flatten();
        let mut names = names.filter_map(Value::as_object).flat_map(Map::keys);
        names.any(|name| {
            let scheme = self.resolve(&self.openapi["components"]["securitySchemes"][name]);
            scheme["scheme"]
                .as_str()
                .is_some_and(|scheme| scheme.eq_ignore_ascii_case("basic"))
        })
    }

    /// Follows `{"$ref": "#/components/schemas/Note"}`.
    fn resolve(&self, value: &'a Value) -> &'a Value {
        let target = value["$ref"]
            .as_str()
            .and_then(|path| path.strip_prefix('#'));
        target
            .and_then(|path| self.openapi.pointer(path))
            .unwrap_or(value)
    }

    /// Something that fits the description.
    fn example(&self, name: &str, schema: &'a Value, user: &str, depth: usize) -> Value {
        let schema = self.resolve(schema);
        let lower = name.to_lowercase();
        let kind = match &schema["type"] {
            Value::Array(kinds) => kinds
                .iter()
                .filter_map(Value::as_str)
                .find(|kind| *kind != "null"),
            kind => kind.as_str(),
        };
        let is_text = kind == Some("string");
        // Before the example, since two users can't have the same one.
        if is_text && (lower.contains("email") || schema["format"] == "email") {
            return format!("{user}@example.com").into();
        }
        if is_text && lower.contains("password") {
            return PASSWORD.into();
        }
        if is_text
            && ["username", "user_name", "login", "handle", "nickname"].contains(&lower.as_str())
        {
            return format!("{user}-example").into();
        }
        if let Some((_, saved)) = lower.strip_suffix("id").and_then(|name| {
            let name = name.trim_end_matches('_');
            self.known
                .values()
                .map(|saved| (name, saved))
                .find(|(name, saved)| name == saved)
        }) {
            return format!("{{{saved}}}").into();
        }
        for given in [
            &schema["example"],
            &schema["examples"][0],
            &schema["const"],
            &schema["default"],
            &schema["enum"][0],
        ] {
            if let Value::String(text) = given
                && self.word != "example"
                && schema["format"].is_null()
                && schema["enum"].is_null()
            {
                let changed = self.fit(format!("{text} {}", self.word), schema);
                let pattern = schema["pattern"].as_str().unwrap_or_default();
                let pattern = Regex::new(pattern);
                if pattern.is_ok_and(|pattern| pattern.is_match(changed.as_str().unwrap())) {
                    return changed;
                }
            }
            if !given.is_null() {
                return given.clone();
            }
        }
        if depth > DEEPEST {
            return Value::Null;
        }
        for several in ["anyOf", "oneOf"] {
            let options = schema[several].as_array().into_iter().flatten();
            let mut options = options.filter(|option| option["type"] != "null");
            if let Some(option) = options.next() {
                return self.example(name, option, user, depth + 1);
            }
        }
        let number = |name: &str| schema[name].as_i64();
        if schema["allOf"].is_array() || schema["properties"].is_object() {
            let mut fields = Map::new();
            for part in schema["allOf"].as_array().into_iter().flatten() {
                if let Value::Object(more) = self.example(name, part, user, depth + 1) {
                    fields.extend(more);
                }
            }
            let required: Vec<_> = schema["required"]
                .as_array()
                .into_iter()
                .flatten()
                .collect();
            for (field, about) in schema["properties"].as_object().into_iter().flatten() {
                let is_needed = required.is_empty() || required.contains(&&json!(field));
                if is_needed && self.resolve(about)["readOnly"] != true {
                    fields.insert(field.clone(), self.example(field, about, user, depth + 1));
                }
            }
            return fields.into();
        }
        match kind {
            Some("integer" | "number") => {
                let least = number("minimum").or(number("exclusiveMinimum").map(|least| least + 1));
                least.unwrap_or(1).max(1).into()
            }
            Some("boolean") => true.into(),
            Some("array") if number("minItems").unwrap_or(0) > 0 => {
                json!([self.example(name, &schema["items"], user, depth + 1)])
            }
            Some("array") => json!([]),
            Some("object") => json!({}),
            _ => match schema["format"].as_str() {
                Some("date") => "2026-01-15".into(),
                Some("date-time") => "2026-01-15T10:00:00Z".into(),
                Some("uuid") => "3f0c2f0e-6c1b-4c39-9d2b-0a4b8f8f2a10".into(),
                Some("uri" | "url") => "https://example.com/".into(),
                _ => self.fit(format!("{name} {}", self.word), schema),
            },
        }
    }

    fn fit(&self, text: String, schema: &Value) -> Value {
        let number = |name: &str| schema[name].as_u64().map(|number| number as usize);
        let mut text = text.trim_start().to_string();
        while text.len() < number("minLength").unwrap_or(0) {
            text = format!("{text} {}", self.word);
        }
        let longest = number("maxLength").unwrap_or(usize::MAX);
        text.chars().take(longest).collect::<String>().into()
    }
}

fn works(answer: &Answer) -> bool {
    matches!(answer.status, Some(200..=399))
}

/// The same value for another user.
fn for_user(text: &str, user: &str) -> String {
    text.replace(USERS[0], user)
}

fn content(request: &Request) -> Map<String, Value> {
    let form = request.form.iter().flatten();
    let form = form.map(|(name, value)| (name.clone(), json!(value)));
    let body = request.body.as_ref().and_then(Value::as_object).cloned();
    body.unwrap_or_default().into_iter().chain(form).collect()
}

/// The path and the value of the token in the answer to a login.
fn find_token(path: &str, body: &Value) -> Option<(String, String)> {
    let inside = |name: &str| match path {
        "" => name.to_string(),
        _ => format!("{path}.{name}"),
    };
    let fields = body.as_object()?;
    let is_token = |name: &str| {
        let name = name.to_lowercase();
        (name.ends_with("token") && !name.contains("refresh")) || name == "jwt"
    };
    let own = fields.iter().find_map(|(name, value)| {
        let token = value
            .as_str()
            .filter(|text| is_token(name) && text.len() > 8)?;
        Some((inside(name), token.to_string()))
    });
    own.or_else(|| {
        fields
            .iter()
            .find_map(|(name, value)| find_token(&inside(name), value))
    })
}

/// What fits a parameter such as `id`, `note_id` or `slug`: from the answer itself, from an object in
/// it or from the first item of its list.
fn find_id(body: &Value, parameter: &str) -> Option<(String, String)> {
    let is_id = parameter.to_lowercase().ends_with("id");
    let names = [parameter, if is_id { "id" } else { parameter }];
    let direct = |value: &Value| {
        names.iter().find_map(|name| match &value[*name] {
            Value::String(text) => Some((name.to_string(), text.clone())),
            Value::Number(number) => Some((name.to_string(), number.to_string())),
            _ => None,
        })
    };
    if let Some(found) = direct(body) {
        return Some(found);
    }
    if let Some((name, value)) = direct(&body[0]) {
        return Some((format!("0.{name}"), value));
    }
    body.as_object()?.iter().find_map(|(field, value)| {
        let (path, value) = direct(value)
            .or_else(|| direct(&value[0]).map(|(name, value)| (format!("0.{name}"), value)))?;
        Some((format!("{field}.{path}"), value))
    })
}

fn singular(name: &str) -> String {
    match name.strip_suffix("ies") {
        Some(start) => format!("{start}y"),
        None => name.strip_suffix('s').unwrap_or(name).into(),
    }
}

fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::new();
    for part in bytes.chunks(3) {
        let number = part
            .iter()
            .fold(0, |number, byte| number << 8 | u32::from(*byte));
        let number = number << (8 * (3 - part.len()));
        for index in 0..4 {
            let digit = DIGITS[(number >> (18 - 6 * index) & 63) as usize];
            text.push(if index <= part.len() {
                digit.into()
            } else {
                '='
            });
        }
    }
    text
}
