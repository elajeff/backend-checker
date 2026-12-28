use std::collections::BTreeMap;
use std::fs;
use std::iter;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::database::{Server, Source};
use crate::init::refuse_without_copy;
use crate::{mysql, sqlite};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub app: App,
    pub database: Option<Database>,
    pub redis: Option<Redis>,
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
    /// Of a Postgres, MySQL or MariaDB database.
    pub url: Option<String>,
    /// The server that gets the copies, if it's another one.
    pub copy_to: Option<String>,
    /// Of SQLite, relative to the folder of the app.
    pub file: Option<PathBuf>,
}

impl Database {
    pub fn is_mysql(&self) -> bool {
        let url = self.url.as_deref().unwrap_or_default();
        url.starts_with("mysql:") || url.starts_with("mariadb:")
    }
}

/// The Redis whose empty databases the versions get.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Redis {
    pub url: String,
}

/// How to start the backend. `start` and `env` can contain `{port}`, the port it has to listen
/// on, and with a database also `{db_port}` and `{db_name}`, or `{db_file}` for SQLite. With Redis
/// it's `{redis_port}`.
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
    /// Allows requests to change a database that isn't copied.
    #[serde(default)]
    pub change_data: bool,
    /// Hosts that are asked once. Every version gets the same answer after that.
    #[serde(default)]
    pub save_answers: Vec<String>,
    #[serde(default)]
    windows: System,
    #[serde(default)]
    linux: System,
    #[serde(default)]
    macos: System,
}

/// What one system needs in place of the usual values, since commands and paths can be different.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct System {
    share: Option<Vec<PathBuf>>,
    build: Option<String>,
    start: Option<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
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
    /// Field to file, to send together with `form` as an upload.
    #[serde(default)]
    pub files: BTreeMap<String, PathBuf>,
    /// Name to path in the JSON answer, such as `token = "user.token"`.
    #[serde(default)]
    pub save: BTreeMap<String, String>,
    /// To send one after the other, once a WebSocket is open.
    #[serde(default)]
    pub messages: Vec<serde_json::Value>,
    /// The status it gets if it's meant to fail.
    pub status: Option<u16>,
    #[serde(default = "once")]
    pub repeat: u32,
}

impl Request {
    /// `WS` isn't a method in HTTP.
    pub fn is_socket(&self) -> bool {
        self.send.starts_with("WS ")
    }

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
    fn adapt_to(&mut self, system: &str) {
        let system = std::mem::take(match system {
            "windows" => &mut self.windows,
            "macos" => &mut self.macos,
            _ => &mut self.linux,
        });
        if let Some(share) = system.share {
            self.share = share;
        }
        if let Some(start) = system.start {
            self.start = start;
        }
        self.build = system.build.or(self.build.take());
        self.env.extend(system.env);
    }

    pub fn ready_path(&self) -> &str {
        self.ready.as_deref().unwrap_or("/")
    }

    /// Without the values that are only known once a version starts.
    pub fn build_env(&self) -> impl Iterator<Item = (&String, &String)> {
        let places = [
            "{port}",
            "{db_port}",
            "{db_name}",
            "{db_file}",
            "{redis_port}",
        ];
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
        refuse_without_copy(self, project)?;
        let Some(database) = &self.database else {
            return Ok(None);
        };
        Ok(Some(match (&database.url, &database.file) {
            (Some(url), None) => {
                let copy_to = database.copy_to.as_deref();
                if database.is_mysql() {
                    return Ok(Some(Source::Mysql(mysql::Server::open(
                        url, copy_to, project,
                    )?)));
                }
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
        let mut settings: Self =
            toml::from_str(&text).with_context(|| format!("can't use {}", path.display()))?;
        settings.app.adapt_to(std::env::consts::OS);
        let database = settings.database.as_ref();
        let has_server = database.is_some_and(|database| database.url.is_some());
        if has_server && !(settings.app.uses("{db_port}") && settings.app.uses("{db_name}")) {
            // The app would connect to its usual database, and the requests would change it.
            bail!("`start` or `env` has to pass {{db_port}} and {{db_name}} to the app");
        }
        if settings.redis.is_some() && !settings.app.uses("{redis_port}") {
            bail!("`start` or `env` has to pass {{redis_port}} to the app");
        }
        let folder = std::path::absolute(path)?;
        let folder = folder.parent().context("the settings file has no folder")?;
        for request in &mut settings.requests {
            for file in request.files.values_mut() {
                *file = folder.join(&*file);
                if !file.is_file() {
                    bail!(
                        "`{}` sends {}, which isn't there",
                        request.send,
                        file.display()
                    );
                }
            }
            if !request.messages.is_empty() && !request.is_socket() {
                bail!(
                    "`{}` has `messages`, which only a WebSocket can send, such as `WS /chat`",
                    request.send
                );
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_what_is_different_on_a_system() {
        let app = |system| {
            let text = r#"
                share = [".env"]
                build = "build"
                start = 'app.exe {port}'
                env = { PORT = "{port}", MODE = "test" }
                [linux]
                share = []
                start = "./app {port}"
                env = { MODE = "ci" }
            "#;
            let mut app: App = toml::from_str(text).unwrap();
            app.adapt_to(system);
            (
                app.share.len(),
                app.build,
                app.start,
                app.env["MODE"].clone(),
            )
        };
        let build = Some("build".to_string());
        let windows = (1, build.clone(), "app.exe {port}".into(), "test".into());
        assert_eq!(app("windows"), windows);
        assert_eq!(app("linux"), (0, build, "./app {port}".into(), "ci".into()));
    }
}
