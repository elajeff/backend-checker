use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub app: App,
    #[serde(default)]
    pub users: BTreeMap<String, User>,
    #[serde(default, rename = "request")]
    pub requests: Vec<Request>,
}

/// How to start the backend. `{port}` in `start` and `env` becomes the port it has to listen on.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    /// Folder the commands run in, relative to the settings file.
    #[serde(default)]
    pub folder: PathBuf,
    /// Paths outside Git that the last commit needs too, such as `node_modules` or `.env`.
    #[serde(default)]
    pub share: Vec<PathBuf>,
    pub build: Option<String>,
    pub start: String,
    /// Path that answers with a 2xx status once the app is up.
    pub ready: String,
    #[serde(default = "default_ready_seconds")]
    pub ready_seconds: u64,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// Headers sent with every request that has this user in `as`.
#[derive(Debug, Deserialize)]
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

fn default_ready_seconds() -> u64 {
    60
}

impl Settings {
    pub fn load(path: &Path) -> Result<Self> {
        let text =
            fs::read_to_string(path).with_context(|| format!("can't read {}", path.display()))?;
        let settings: Self =
            toml::from_str(&text).with_context(|| format!("can't use {}", path.display()))?;
        for request in &settings.requests {
            if let Some(user) = &request.user
                && !settings.users.contains_key(user)
            {
                bail!("`{}` is sent as {user}, who isn't in [users]", request.send);
            }
        }
        Ok(settings)
    }
}
