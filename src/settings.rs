use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub app: App,
}

/// How to start the backend. `{port}` in `start` and `env` becomes the port it has to listen on.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    /// Folder the commands run in, relative to the settings file.
    #[serde(default)]
    pub folder: PathBuf,
    pub build: Option<String>,
    pub start: String,
    /// Path that answers with a 2xx status once the app is up.
    pub ready: String,
    #[serde(default = "default_ready_seconds")]
    pub ready_seconds: u64,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

fn default_ready_seconds() -> u64 {
    60
}

impl Settings {
    pub fn load(path: &Path) -> Result<Self> {
        let text =
            fs::read_to_string(path).with_context(|| format!("can't read {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("can't use {}", path.display()))
    }
}
