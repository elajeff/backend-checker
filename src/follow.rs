use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::{env, fs};

use anyhow::Result;
use serde_json::json;

use crate::edits::{Followed, Lines};
use crate::settings::App;

/// Finds out which of the edited lines an app runs, without a change to the app.
pub struct Follower {
    folder: PathBuf,
    pub env: BTreeMap<String, OsString>,
}

impl Follower {
    /// For the version in `project`. `name` keeps the runs apart.
    pub fn start(app: &App, project: &Path, name: &str, edited: &Lines) -> Result<Self> {
        let folder = format!("backend-checker-{}-{name}", std::process::id());
        let folder = env::temp_dir().join(folder);
        let mut follower = Self {
            env: BTreeMap::new(),
            folder,
        };
        if edited.is_empty() {
            return Ok(follower);
        }
        fs::create_dir_all(&follower.folder)?;
        let files: BTreeMap<_, Vec<_>> = edited
            .iter()
            .map(|(file, lines)| (file, lines.keys().collect()))
            .collect();
        let edited = json!({ "root": project, "files": files });
        fs::write(follower.folder.join("edited.json"), edited.to_string())?;
        let script = follower.folder.join("sitecustomize.py");
        fs::write(script, include_str!("follow.py"))?;

        const PATH: &str = "PYTHONPATH";
        let usual = app.env.get(PATH).map(OsString::from);
        let usual = usual.or_else(|| env::var_os(PATH)).unwrap_or_default();
        // An empty one would stand for the current folder.
        let folders = env::split_paths(&usual).filter(|path| !path.as_os_str().is_empty());
        let path = env::join_paths([follower.folder.clone()].into_iter().chain(folders))?;
        follower.env.insert(PATH.into(), path);
        Ok(follower)
    }

    /// Call this after the app has stopped.
    pub fn finish(self) -> Followed {
        let mut followed = Followed::default();
        let notes = fs::read_to_string(self.folder.join("notes")).unwrap_or_default();
        for note in notes.lines() {
            let mut parts = note.splitn(3, '\t');
            let (Some(what), Some(line), Some(file)) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let place = (file.to_string(), line.parse().unwrap_or_default());
            match what {
                "started" => followed.started = true,
                "loaded" => drop(followed.loaded.insert(place.0)),
                "code" => drop(followed.code.insert(place)),
                _ => drop(followed.ran.insert(place)),
            }
        }
        followed
    }
}

impl Drop for Follower {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.folder);
    }
}
