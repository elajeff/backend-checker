use std::collections::{BTreeMap, HashSet};
use std::ffi::OsString;
use std::hash::{BuildHasher, RandomState};
use std::path::{Path, PathBuf};
use std::{env, fs};

use anyhow::Result;
use serde_json::json;

use crate::edits::{Followed, Lines, ending};
use crate::jvm::Listener;
use crate::outside::Outside;
use crate::settings::App;
use crate::sqlite::Copy;

const NODE_OPTIONS: &str = "NODE_OPTIONS";
const JAVA_OPTIONS: &str = "JAVA_TOOL_OPTIONS";

/// Finds out which of the edited lines an app runs, gives it a copy of its SQLite file, listens to its
/// statements and sends its calls to `Outside`, without a change to the app.
pub struct Follower {
    /// For the scripts and what they write down.
    folder: PathBuf,
    /// How much of the notes was read so far.
    read: usize,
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
        outside: &Outside,
    ) -> Result<Self> {
        // The app runs the scripts in it. On a shared computer, somebody else could make a folder
        // with a name they can guess and put their own there.
        let random = RandomState::new().hash_one(name);
        let folder = format!("backend-checker-{name}-{random:x}");
        let mut follower = Self {
            folder: env::temp_dir().join(folder),
            jvm: None,
            read: 0,
            env: BTreeMap::new(),
        };
        fs::create_dir(&follower.folder)?;
        let written_in = |endings: &[&str]| -> Lines {
            let files = edited.iter();
            let files = files.filter(|(file, _)| endings.contains(&ending(file)));
            files
                .map(|(file, lines)| (file.clone(), lines.clone()))
                .collect()
        };
        let (python, java) = (written_in(&["py"]), written_in(&["java"]));
        let node = written_in(&["cjs", "cts", "js", "jsx", "mjs", "mts", "ts", "tsx"]);
        follower.hold_in_java(app, outside)?;
        if !java.is_empty() {
            follower.follow_java(project, java)?;
        }
        let input = json!({
            "elsewhere": outside.elsewhere,
            "anywhere": outside.anywhere,
            "anywhereInNode": outside.anywhere_in_node,
        });
        fs::write(follower.folder.join("outside.json"), input.to_string())?;
        fs::write(
            follower.folder.join("certificate.pem"),
            &outside.certificate,
        )?;
        follower.follow_python(app, project, &python, database)?;
        follower.hold_in_node(app, outside)?;
        if !node.is_empty() {
            follower.follow_node(project, &node)?;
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
        let database = database
            .map(|(database, port)| json!({ "originals": database.originals, "copy": database.path, "port": port }));
        let input = json!({ "root": project, "files": numbers(edited), "database": database });
        fs::write(self.folder.join("input.json"), input.to_string())?;
        let script = self.folder.join("sitecustomize.py");
        fs::write(script, include_str!("follow.py"))?;
        let script = self.folder.join("backend_checker_hold.py");
        fs::write(script, include_str!("hold.py"))?;

        const PATH: &str = "PYTHONPATH";
        let usual = usual_value(app, PATH);
        // An empty one would stand for the current folder.
        let folders = env::split_paths(&usual).filter(|path| !path.as_os_str().is_empty());
        let path = env::join_paths([self.folder.clone()].into_iter().chain(folders))?;
        self.env.insert(PATH.into(), path);
        Ok(())
    }

    fn hold_in_node(&mut self, app: &App, outside: &Outside) -> Result<()> {
        // Node only reads one file, and the app can need what's in its own.
        const CERTIFICATES: &str = "NODE_EXTRA_CA_CERTS";
        let own = fs::read(usual_value(app, CERTIFICATES)).unwrap_or_default();
        let file = self.folder.join("node-certificates.pem");
        fs::write(&file, [outside.certificate.as_bytes(), &own].concat())?;
        self.env.insert(CERTIFICATES.into(), file.into());
        self.env
            .insert(NODE_OPTIONS.into(), usual_value(app, NODE_OPTIONS));
        self.load_in_node("hold.js", include_str!("hold.js"))
    }

    fn follow_node(&mut self, project: &Path, edited: &Lines) -> Result<()> {
        let input = json!({ "root": project, "files": numbers(edited) });
        fs::write(self.folder.join("node.json"), input.to_string())?;
        self.load_in_node("follow.js", include_str!("follow.js"))
    }

    fn load_in_node(&mut self, name: &str, script: &str) -> Result<()> {
        let file = self.folder.join(name);
        fs::write(&file, script)?;
        // A backslash would be an escape in the quotes.
        let file = file.display().to_string().replace('\\', "/");
        let options = self.env.entry(NODE_OPTIONS.into()).or_default();
        options.push(format!(" --require \"{file}\""));
        Ok(())
    }

    /// Java has settings for a proxy. It doesn't use one for connections to this computer.
    fn hold_in_java(&mut self, app: &App, outside: &Outside) -> Result<()> {
        let trust_store = self.folder.join("trusted.jks");
        fs::write(&trust_store, &outside.trust_store)?;
        let trust_store = trust_store.display();
        let mut options = usual_value(app, JAVA_OPTIONS);
        options.push(format!(
            " \"-Djavax.net.ssl.trustStore={trust_store}\" -Djavax.net.ssl.trustStoreType=JKS"
        ));
        for proxy in ["http.proxy", "https.proxy", "socksProxy"] {
            let port = outside.proxy;
            options.push(format!(" -D{proxy}Host=127.0.0.1 -D{proxy}Port={port}"));
        }
        self.env.insert(JAVA_OPTIONS.into(), options);
        Ok(())
    }

    fn follow_java(&mut self, project: &Path, edited: Lines) -> Result<()> {
        let listener = Listener::start(project, edited)?;
        let options = self.env.entry(JAVA_OPTIONS.into()).or_default();
        options.push(format!(
            " -agentlib:jdwp=transport=dt_socket,server=n,suspend=y,address=127.0.0.1:{}",
            listener.port
        ));
        self.jvm = Some(listener);
        Ok(())
    }

    /// What the scripts have written down since the last call.
    pub fn new_notes(&mut self) -> String {
        let notes = fs::read_to_string(self.folder.join("notes")).unwrap_or_default();
        // The last line can still be on its way.
        let end = notes.rfind('\n').map_or(0, |end| end + 1);
        let new = notes[self.read.min(end)..end].to_string();
        self.read = end;
        new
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
        // In Node one line can have more than one place, such as `12:4` and `12:20`.
        let (mut code, mut ran) = (HashSet::new(), HashSet::new());
        for note in notes.lines() {
            let mut parts = note.splitn(3, '\t');
            let (Some(what), Some(place), Some(file)) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            match what {
                "started" => drop(followed.started.insert("py")),
                "loaded" => drop(followed.loaded.insert(file.into())),
                "code" => drop(code.insert((file, place))),
                "ran" => drop(ran.insert((file, place))),
                _ => {}
            }
        }
        let line = |(file, place): &(&str, &str)| {
            let line = place.split(':').next().unwrap_or_default();
            (file.to_string(), line.parse().unwrap_or_default())
        };
        let not_ran: HashSet<_> = code.difference(&ran).map(line).collect();
        let (ran_partly, all_ran): (Vec<_>, Vec<_>) = ran
            .iter()
            .map(line)
            .partition(|place| not_ran.contains(place));
        followed.code.extend(code.iter().map(line));
        followed.ran.extend(all_ran);
        followed.ran_partly.extend(ran_partly);
        followed
    }
}

fn numbers(edited: &Lines) -> BTreeMap<&String, Vec<&u32>> {
    let files = edited.iter();
    files
        .map(|(file, lines)| (file, lines.keys().collect()))
        .collect()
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
