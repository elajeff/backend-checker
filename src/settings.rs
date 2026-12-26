use std::collections::BTreeMap;
use std::fs;
use std::iter;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::database::{Server, Source};
use crate::sqlite;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub app: App,
    pub database: Option<Database>,
    /// How long to watch the app before the first request, to learn what it does on its own.
    #[serde(default = "default_idle_seconds")]
    pub idle_seconds: u64,
    #[serde(default)]
    pub users: BTreeMap<String, User>,
    #[serde(default, rename = "request")]
    pub requests: Vec<Request>,
}

/// The database to copy for each version. The original is only read.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Database {
    /// Of a Postgres database.
    pub url: Option<String>,
    /// The Postgres server that gets the copies, if it's another one.
    pub copy_to: Option<String>,
    /// Of SQLite, relative to the folder of the app.
    pub file: Option<PathBuf>,
}

/// How to start the backend. `start` and `env` can contain `{port}`, the port it has to listen
/// on, and with a database also `{db_port}` and `{db_name}`, or `{db_file}` for SQLite.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    /// Folder the commands run in, relative to the settings file.
    #[serde(default)]
    pub folder: PathBuf,
    /// Paths outside Git that the last commit needs too, such as `node_modules` or `.env`.
    #[serde(default)]
    pub share: Vec<PathBuf>,
    /// Automatic checks only run after an edit to one of these. Empty means after any edit.
    #[serde(default)]
    pub watch: Vec<String>,
    pub build: Option<String>,
    pub start: String,
    /// Path that answers with a 2xx status once the app is up. Without one, any answer to `/` that
    /// isn't a server error will do.
    pub ready: Option<String>,
    /// Path of the app's OpenAPI description in JSON, to list endpoints without a request.
    pub openapi: Option<String>,
    #[serde(default = "default_ready_seconds")]
    pub ready_seconds: u64,
    /// How long to wait for the answer to a request.
    #[serde(default = "default_answer_seconds")]
    pub answer_seconds: u64,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Hosts of other services that really get what the app sends them.
    #[serde(default)]
    pub let_through: Vec<String>,
}

/// Headers sent with every request that has this user in `as`.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct User {
    pub headers: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// Method and path, such as `GET /items/{item}`.
    pub send: String,
    #[serde(rename = "as")]
    pub user: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    pub body: Option<serde_json::Value>,
    pub form: Option<BTreeMap<String, String>>,
    /// Name to path in the JSON answer, such as `token = "user.token"`.
    #[serde(default)]
    pub save: BTreeMap<String, String>,
    /// The status it gets if it's meant to fail.
    pub status: Option<u16>,
    #[serde(default = "once")]
    pub repeat: u32,
}

impl Request {
    pub fn label(&self) -> String {
        match &self.user {
            Some(user) => format!("{} as {user}", self.send),
            None => self.send.clone(),
        }
    }
}

fn once() -> u32 {
    1
}

fn default_idle_seconds() -> u64 {
    1
}

fn default_ready_seconds() -> u64 {
    60
}

fn default_answer_seconds() -> u64 {
    30
}

impl App {
    pub fn ready_path(&self) -> &str {
        self.ready.as_deref().unwrap_or("/")
    }

    /// Without the values that are only known once a version starts.
    pub fn build_env(&self) -> impl Iterator<Item = (&String, &String)> {
        let places = ["{port}", "{db_port}", "{db_name}", "{db_file}"];
        let is_known = move |value: &str| !places.iter().any(|name| value.contains(name));
        self.env.iter().filter(move |(_, value)| is_known(value))
    }

    pub fn uses(&self, name: &str) -> bool {
        self.start.contains(name) || self.env.values().any(|value| value.contains(name))
    }
}

impl Settings {
    /// Has to live longer than the copies made from it.
    pub fn open_database(&self, project: &Path) -> Result<Option<Source>> {
        let Some(database) = &self.database else {
            return Ok(None);
        };
        Ok(Some(match (&database.url, &database.file) {
            (Some(url), None) => {
                let copy_to = database.copy_to.as_deref();
                Source::Postgres(Box::new(Server::open(url, copy_to, project)?))
            }
            (None, Some(path)) => Source::Sqlite(sqlite::File::open(path, project)?),
            _ => bail!("[database] needs either `url` or `file`"),
        }))
    }

    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            bail!(
                "there's no {} here. `backend-checker init` writes one, in the folder of your backend",
                path.display()
            );
        }
        let text =
            fs::read_to_string(path).with_context(|| format!("can't read {}", path.display()))?;
        let settings: Self =
            toml::from_str(&text).with_context(|| format!("can't use {}", path.display()))?;
        let database = settings.database.as_ref();
        let is_postgres = database.is_some_and(|database| database.url.is_some());
        if is_postgres && !(settings.app.uses("{db_port}") && settings.app.uses("{db_name}")) {
            // The app would connect to its usual database, and the requests would change it.
            bail!("`start` or `env` has to pass {{db_port}} and {{db_name}} to the app");
        }
        for request in &settings.requests {
            if let Some(user) = &request.user
                && !settings.users.contains_key(user)
            {
                bail!("`{}` is sent as {user}, who isn't in [users]", request.send);
            }
        }
        Ok(settings)
    }

    /// Every request as often as it's sent.
    pub fn sent(&self) -> impl Iterator<Item = &Request> {
        let requests = self.requests.iter();
        requests.flat_map(|request| iter::repeat_n(request, request.repeat as usize))
    }

    /// The folder of the app, for settings loaded from `config`.
    pub fn folder(&self, config: &Path) -> Result<PathBuf> {
        Ok(std::path::absolute(config)?
            .parent()
            .context("the settings file has no folder")?
            .join(&self.app.folder))
    }
}
