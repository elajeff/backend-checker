use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::{env, fs};

use anyhow::Result;
use serde_json::json;

use crate::edits::{Followed, Lines, ending};
use crate::jvm::Listener;
use crate::settings::App;
use crate::sqlite::Copy;

/// Finds out which of the edited lines an app runs, gives it a copy of its SQLite file and listens to
/// its statements, without a change to the app.
pub struct Follower {
    /// For the Python script and what it writes down.
    folder: PathBuf,
    jvm: Option<Listener>,
    pub env: BTreeMap<String, OsString>,
}

impl Follower {
    /// For the version in `project`. `name` keeps the runs apart. The statements of the `database`
    /// go to the port with it.
    pub fn start(
        app: &App,
        project: &Path,
        name: &str,
        edited: &Lines,
        database: Option<(&Copy, u16)>,
    ) -> Result<Self> {
        let folder = format!("backend-checker-{}-{name}", std::process::id());
        let mut follower = Self {
            folder: env::temp_dir().join(folder),
            jvm: None,
            env: BTreeMap::new(),
        };
        let written_in = |language: &str| -> Lines {
            let files = edited.iter().filter(|(file, _)| ending(file) == language);
            files
                .map(|(file, lines)| (file.clone(), lines.clone()))
                .collect()
        };
        let (python, java) = (written_in("py"), written_in("java"));
        if !python.is_empty() || database.is_some() {
            follower.follow_python(app, project, &python, database)?;
        }
        if !java.is_empty() {
            follower.follow_java(app, project, java)?;
        }
        Ok(follower)
    }

    fn follow_python(
        &mut self,
        app: &App,
        project: &Path,
        edited: &Lines,
        database: Option<(&Copy, u16)>,
    ) -> Result<()> {
        fs::create_dir_all(&self.folder)?;
        let files: BTreeMap<_, Vec<_>> = edited
            .iter()
            .map(|(file, lines)| (file, lines.keys().collect()))
            .collect();
        let database = database
            .map(|(database, port)| json!({ "originals": database.originals, "copy": database.path, "port": port }));
        let input = json!({ "root": project, "files": files, "database": database });
        fs::write(self.folder.join("input.json"), input.to_string())?;
        let script = self.folder.join("sitecustomize.py");
        fs::write(script, include_str!("follow.py"))?;

        const PATH: &str = "PYTHONPATH";
        let usual = usual_value(app, PATH);
        // An empty one would stand for the current folder.
        let folders = env::split_paths(&usual).filter(|path| !path.as_os_str().is_empty());
        let path = env::join_paths([self.folder.clone()].into_iter().chain(folders))?;
        self.env.insert(PATH.into(), path);
        Ok(())
    }

    fn follow_java(&mut self, app: &App, project: &Path, edited: Lines) -> Result<()> {
        const OPTIONS: &str = "JAVA_TOOL_OPTIONS";
        let listener = Listener::start(project, edited)?;
        let mut options = usual_value(app, OPTIONS);
        options.push(format!(
            " -agentlib:jdwp=transport=dt_socket,server=n,suspend=y,address=127.0.0.1:{}",
            listener.port
        ));
        self.env.insert(OPTIONS.into(), options);
        self.jvm = Some(listener);
        Ok(())
    }

    /// Whether the Python script has written this down. `copy` means it's there to give the app its
    /// copy of the database, and `opened` that the app has opened it.
    pub fn noted(&self, what: &str) -> bool {
        let notes = fs::read_to_string(self.folder.join("notes")).unwrap_or_default();
        notes
            .lines()
            .any(|note| note.split('\t').next() == Some(what))
    }

    /// Call this after the app has stopped.
    pub fn finish(mut self) -> Followed {
        let mut followed = self.jvm.take().map(Listener::finish).unwrap_or_default();
        let notes = fs::read_to_string(self.folder.join("notes")).unwrap_or_default();
        for note in notes.lines() {
            let mut parts = note.splitn(3, '\t');
            let (Some(what), Some(line), Some(file)) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let place = (file.to_string(), line.parse().unwrap_or_default());
            match what {
                "started" => drop(followed.started.insert("py")),
                "loaded" => drop(followed.loaded.insert(place.0)),
                "code" => drop(followed.code.insert(place)),
                "ran" => drop(followed.ran.insert(place)),
                _ => {}
            }
        }
        followed
    }
}

/// What the app would get without the change made here.
fn usual_value(app: &App, name: &str) -> OsString {
    let setting = app.env.get(name).map(OsString::from);
    setting.or_else(|| env::var_os(name)).unwrap_or_default()
}

impl Drop for Follower {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.folder);
    }
}
