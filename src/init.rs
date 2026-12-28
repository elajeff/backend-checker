mod database;
mod redis;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, absolute};
use std::thread;
use std::time::SystemTime;

use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::Value;

use crate::app::is_used;
use crate::check::ONLY_ONE_STARTED;
use crate::checkout::{self, git};
use crate::commits;
use crate::database::Source;
use crate::edits::{Lines, is_test};
use crate::routes;
use crate::run::Version;
use crate::settings::{App, Database, Settings};

pub use redis::warn_if_shared;

/// Stops before the requests change a database that isn't copied, unless the settings allow it.
pub fn refuse_without_copy(settings: &Settings, folder: &Path) -> Result<()> {
    let App {
        env, change_data, ..
    } = &settings.app;
    if *change_data {
        return Ok(());
    }
    let copied = settings.database.as_ref();
    let found = database::without_copy(folder, &above(folder)?, copied, env)?;
    let Some(place) = found else {
        return Ok(());
    };
    bail!(
        "\
the requests of a check would change your real data, since the database in {place} isn't copied. \
backend-checker can only copy PostgreSQL, MySQL, MariaDB and SQLite so far, and for those the \
settings need [database]. For another one, start a second database with test data and put its address into \
[app.env]. If the requests may change the usual one, allow it with this line. Only the user can \
decide that:

  [app]
  change_data = true
"
    )
}

/// Dependencies and settings that are usually not in Git.
const SHARED: [&str; 6] = [
    "node_modules",
    ".venv",
    "venv",
    ".env",
    ".env.local",
    ".env.development",
];

/// Where FastAPI, springdoc, NestJS and APIFairy serve their descriptions. In NestJS it depends on
/// the path of the documentation, which is `api` or `docs` in most projects.
const OPENAPI: [&str; 9] = [
    "/openapi.json",
    "/v3/api-docs",
    "/api-json",
    "/docs-json",
    "/apispec.json",
    "/api/openapi.json",
    "/api/v1/openapi.json",
    "/api/docs-json",
    "/api/schema/?format=json",
];

/// Names for the port of a Node app. The others in a `.env` file, such as `MAIL_PORT`, belong to
/// something else.
const PORTS: [&str; 5] = ["PORT", "APP_PORT", "SERVER_PORT", "HTTP_PORT", "API_PORT"];

/// Packages that send or change something outside this machine, or cost money. For scoped ones the
/// scope is enough.
const SERVICES: [&str; 32] = [
    "@ai-sdk",
    "@anthropic-ai",
    "@aws-sdk",
    "@google/genai",
    "@sendgrid",
    "@supabase",
    "aiosmtplib",
    "anthropic",
    "boto3",
    "cloudinary",
    "discord.js",
    "discord.py",
    "django-anymail",
    "fastapi-mail",
    "firebase-admin",
    "flask-mail",
    "google-genai",
    "nodemailer",
    "openai",
    "python-telegram-bot",
    "razorpay",
    "resend",
    "sendgrid",
    "sendgrid-java",
    "software.amazon.awssdk",
    "spring-boot-starter-mail",
    "stripe",
    "stripe-java",
    "supabase",
    "telegraf",
    "twilio",
    "web-push",
];

const NODE: &str = "a Node app";

/// What goes into the settings file.
#[derive(Default)]
struct Found {
    kind: &'static str,
    share: Vec<String>,
    build: Option<String>,
    start: String,
    openapi: Option<&'static str>,
    env: BTreeMap<String, String>,
    database: Option<Database>,
    /// The address of a Redis.
    redis: Option<String>,
}

/// Writes a settings file for the backend in the folder of `config`, and starts it once to see if
/// that works.
pub fn init(config: &Path) -> Result<()> {
    if config.exists() {
        bail!("{} already exists", config.display());
    }
    let config = absolute(config)?;
    let folder = config.parent().context("the settings file has no folder")?;
    if git(folder, &["rev-parse", "HEAD"]).is_err() {
        bail!("backend-checker compares with the last commit in Git, so the project needs one");
    }
    let above = above(folder)?;
    let mut found = find_backend(folder, &above)?;
    found.share = above
        .iter()
        .flat_map(|above| SHARED.map(|name| format!("{above}{name}")))
        .filter(|path| folder.join(path).exists())
        .filter(|path| git(folder, &["ls-files", "--error-unmatch", path]).is_err())
        .collect();
    let mut others = Vec::new();
    if let Some(database) = database::find(folder, &above)? {
        found.env.extend(database.env);
        found.database = Some(database.place);
        others = database.others;
    }

    println!("Found {}.", found.kind);
    match &found.database {
        Some(Database {
            file: Some(file), ..
        }) => {
            println!("Found the database {}.", file.display());
        }
        Some(Database { url, copy_to, .. }) => {
            let url = url.as_deref().unwrap_or_default();
            println!(
                "Found the database {}.",
                url.rsplit('/').next().unwrap_or_default()
            );
            if let Some(copy_to) = copy_to {
                let (tool, start) = match copy_to.as_str() {
                    database::SUPABASE => ("pg_dump", "supabase start"),
                    database::MYSQL => (
                        "mysqldump",
                        "docker run -d --tmpfs /var/lib/mysql -e MYSQL_ROOT_PASSWORD=root -p 127.0.0.1:53306:3306 mysql:8.4",
                    ),
                    _ => (
                        "pg_dump",
                        "docker run -d -e POSTGRES_PASSWORD=postgres -p 127.0.0.1:55432:5432 postgres:18",
                    ),
                };
                println!(
                    "\
A check only reads it, with {tool}, and puts the copies on another server on this machine, since it's \
online or its login can't create databases. If that server isn't running yet, start it with this, or \
put another one into `copy_to`:

  {start}
"
                );
            }
        }
        None if let Some(file) = database::reads_url(folder) => println!(
            "\
{file} reads DATABASE_URL, but no .env file has it. Until the copy gets its own database, requests \
change yours. If it's PostgreSQL, add this to backend-checker.toml, with your own login and name:

  [app.env]
  DATABASE_URL = \"postgresql://user:password@127.0.0.1:{{db_port}}/{{db_name}}\"

  [database]
  url = \"postgresql://user:password@localhost:5432/name\"
"
        ),
        None if let Some((file, [name, scheme, port])) =
            database::DJANGO.iter().find_map(|[engine, rest @ ..]| {
                Some((database::in_django_settings(folder, engine)?, rest))
            }) =>
        {
            println!(
                "\
{file} uses {name}, but no .env file has the address. Until the copy gets its own database, \
requests change yours. Let that file read the name and the port from the environment:

  'NAME': os.environ.get('DB_NAME', '...'),
  'PORT': os.environ.get('DB_PORT', '{port}'),

Then add this to backend-checker.toml, with your own login and name in the url:

  [app.env]
  DB_NAME = \"{{db_name}}\"
  DB_PORT = \"{{db_port}}\"

  [database]
  url = \"{scheme}://user:password@localhost:{port}/name\"
"
            );
        }
        None => println!(
            "Found no PostgreSQL, MySQL or SQLite database. If the app uses one, add it as \
             [database] before the first check, or the requests change it."
        ),
    }
    if !others.is_empty() {
        println!(
            "\
It isn't the one in {}. That one isn't copied, so if the app uses it, requests change it. If it \
doesn't, `backend-checker requests` can write the first ones.",
            others.join(", ")
        );
    }
    if let Some(redis) = redis::find(folder, &above)? {
        println!(
            "Found Redis. Each version gets empty numbered databases on port {}.",
            redis.port
        );
        if !is_used(redis.port) {
            println!(
                "\
The app's own is on another machine, and this one needs its own for the check. Start it with this:

  docker run -d -p 127.0.0.1:{}:6379 redis:8
",
                redis.port
            );
        }
        found.env.extend(redis.env);
        found.redis = Some(redis.url);
    }
    let services = find_services(folder)?;
    if !services.is_empty() {
        println!(
            "\
Found {}. A check holds back emails and calls that change something at another service. The app \
gets an empty answer, as if it had worked. If it needs a real one, such as from a language model, \
add this to backend-checker.toml with the name of the service. Then it's asked once, and both \
versions get that answer from then on:

  [app]
  save_answers = [\"api.example.com\"]
",
            services.join(", ")
        );
    }
    println!("Building and starting a copy, to see if that works.");
    let result = try_out(folder, &mut found);
    fs::write(&config, found.to_toml())?;
    result.with_context(|| format!("wrote {}, but it doesn't work yet", config.display()))?;
    println!("It does. The settings are in {}.\n", config.display());
    let mut has_requests = false;
    // Without a copy of the database they'd change the one the app uses.
    if found.openapi.is_some() && found.database.is_some() && others.is_empty() {
        println!("Trying the routes the app describes, to write the first requests.");
        match routes::add_requests(&config) {
            Ok(count) => has_requests = count > 0,
            Err(error) => println!("That didn't work: {error:#}\n"),
        }
    }
    let next = match has_requests {
        true => "\nLook through them. To have a check run after every AI edit",
        false => "Now it needs requests to send. To have your AI write them after its next edit",
    };
    println!(
        "\
{next}, turn that on:

  backend-checker auto on

Or record some yourself. Stop your dev server, run this with the port it uses, click through your \
app and press Enter:

  backend-checker record <port>

After an edit, `backend-checker` runs a check."
    );
    commits::offer()
}

/// Runs a copy of the project and not the project itself, to see if something is missing in `share`.
fn try_out(folder: &Path, found: &mut Found) -> Result<()> {
    let mut settings: Settings = toml::from_str(&found.to_toml())?;
    let _lock = checkout::lock(folder)?;
    let files = checkout::snapshot(folder)?;
    let copy = checkout::check_out(folder, &files, &settings.app.share, &[])?;
    checkout::build(&settings.app, &copy)?;
    let database = settings.open_database(folder)?;
    let database = database.as_ref();
    let before = SystemTime::now();
    let mut version = start_twice(&settings, database, &copy);
    if found.kind == NODE
        && let Some(file) = built_since(before, &copy)
    {
        drop(version);
        // The scripts that build and start mostly read `.env` too.
        let env = found.share.iter().find(|path| path.ends_with(".env"));
        let env = env.map_or(String::new(), |path| format!("--env-file={path} "));
        settings.app.start = format!("node {env}{file}");
        version = start_twice(&settings, database, &copy).with_context(|| {
            format!(
                "`{}` also builds the app, and a check starts the old version twice in the same \
                 folder. `start` has to be a command that only runs it, but `{}` doesn't work",
                found.start, settings.app.start
            )
        });
        if version.is_ok() {
            println!(
                "`{}` also builds the app, so `start` is `{}`.",
                found.start, settings.app.start
            );
            found.start = settings.app.start.clone();
        }
    }
    let version = version?;
    found.openapi = OPENAPI.into_iter().find(|path| {
        let text = version.session.get(path).unwrap_or_default();
        serde_json::from_str::<Value>(&text).is_ok_and(|value| value["paths"].is_object())
    });
    Ok(())
}

/// As a check does with the old version.
fn start_twice<'a>(
    settings: &'a Settings,
    database: Option<&Source>,
    copy: &Path,
) -> Result<Version<'a>> {
    let nothing = Lines::new();
    let start = |name| Version::start(settings, database, copy, name, &nothing);
    let (first, second) = thread::scope(|scope| {
        let second = scope.spawn(|| start("again"));
        (start("old"), second.join().unwrap())
    });
    match (first, second) {
        (Ok(version), Ok(_)) => Ok(version),
        (Err(error), Err(_)) => Err(error),
        (Err(error), Ok(_)) | (Ok(_), Err(error)) => Err(error.context(ONLY_ONE_STARTED)),
    }
}

/// The JavaScript file that starts the app, if the code was built after `time`.
fn built_since(time: SystemTime, copy: &Path) -> Option<String> {
    let mut found = Vec::new();
    let mut folders = vec![String::new()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(copy.join(&folder)).ok()?.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            // Caches start with a dot.
            if name == "node_modules" || name.starts_with('.') {
                continue;
            }
            let path = format!("{folder}{name}");
            let is_new = || Some(entry.metadata().ok()?.modified().ok()? >= time);
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                folders.push(path + "/");
            } else if name.ends_with(".js") && is_new() == Some(true) {
                let is_main = ["main.js", "index.js", "server.js", "app.js"].contains(&&*name);
                found.push((!is_main, path.matches('/').count(), path));
            }
        }
    }
    found.into_iter().min().map(|(_, _, path)| path)
}

/// The folder itself and the ones above it in the repository, as `""`, `"../"` and so on.
fn above(folder: &Path) -> Result<Vec<String>> {
    let to_top = git(folder, &["rev-parse", "--show-cdup"])?;
    let count = to_top.matches("../").count();
    Ok((0..=count).map(|count| "../".repeat(count)).collect())
}

fn find_services(folder: &Path) -> Result<Vec<&'static str>> {
    let manifests = [
        "package.json",
        "pyproject.toml",
        "pom.xml",
        "build.gradle*",
        "*requirements*.txt",
    ];
    let list = ["ls-files", "-co", "--exclude-standard"];
    let files = git(folder, &[&list[..], &manifests[..]].concat())?;
    let mut names = Vec::new();
    for file in files.lines() {
        let text = fs::read_to_string(folder.join(file)).unwrap_or_default();
        if file == "package.json" {
            // Scripts and tools for development often have the same names.
            let package: Value = serde_json::from_str(&text).unwrap_or_default();
            let packages = package["dependencies"].as_object().into_iter().flatten();
            names.extend(packages.map(|(name, _)| name.clone()));
        } else {
            let text = text.to_lowercase().replace('_', "-");
            let words = text.split(|c: char| !c.is_alphanumeric() && !".-".contains(c));
            names.extend(words.map(str::to_string));
        }
    }
    let is_used = |service: &&str| {
        let scope = format!("{service}/");
        let is_it = |name: &String| name == service || name.starts_with(&scope);
        names.iter().any(is_it)
    };
    Ok(SERVICES.into_iter().filter(is_used).collect())
}

fn find_backend(folder: &Path, above: &[String]) -> Result<Found> {
    let read = |name: &str| fs::read_to_string(folder.join(name)).unwrap_or_default();
    let port = |name: &str| BTreeMap::from([(name.to_string(), "{port}".to_string())]);

    // The script that brings the right version of a build tool. In a project with several parts it's
    // in the folder above.
    let wrapper = |[windows, other]: [&str; 2], usual: &str| {
        let name = if cfg!(windows) { windows } else { other };
        let mut paths = above.iter().map(|above| format!("{above}{name}"));
        let path = paths.find(|path| folder.join(path).exists());
        // `cmd` needs the backslash, and `sh` doesn't look in the current folder by itself.
        path.map_or(usual.to_string(), |path| match cfg!(windows) {
            true => format!(".\\{}", path.replace('/', "\\")),
            false => format!("./{path}"),
        })
    };

    if read("pom.xml").contains("spring-boot") {
        let maven = wrapper(["mvnw.cmd", "mvnw"], "mvn");
        // The jar has the version in its name, and the last commit can have another one. The options
        // are for projects that make a second jar with their code or its documentation.
        let maven =
            format!("{maven} -q -DskipTests -Dmaven.source.skip -Dmaven.javadoc.skip package");
        let build = match cfg!(windows) {
            true => format!("del /q target\\*.jar 2>nul & {maven} && ren target\\*.jar app.jar"),
            false => format!("rm -f target/*.jar; {maven} && mv target/*.jar target/app.jar"),
        };
        return Ok(Found {
            kind: "a Spring Boot app built with Maven",
            build: Some(build),
            start: "java -jar target/app.jar".into(),
            env: port("SERVER_PORT"),
            ..Found::default()
        });
    }
    if (read("build.gradle") + &read("build.gradle.kts")).contains("org.springframework.boot") {
        let gradle = wrapper(["gradlew.bat", "gradlew"], "gradle");
        // Without a name in `settings.gradle`, the jar is named after the folder, and the copy is in
        // another one.
        let build = match cfg!(windows) {
            true => format!(
                "del /q build\\libs\\*.jar 2>nul & {gradle} -q bootJar && ren build\\libs\\*.jar app.jar"
            ),
            false => format!(
                "rm -f build/libs/*.jar; {gradle} -q bootJar && mv build/libs/*.jar build/libs/app.jar"
            ),
        };
        return Ok(Found {
            kind: "a Spring Boot app built with Gradle",
            build: Some(build),
            start: "java -jar build/libs/app.jar".into(),
            env: port("SERVER_PORT"),
            ..Found::default()
        });
    }
    if let Some((kind, start)) = find_python(folder)? {
        let program = if cfg!(windows) {
            "Scripts\\python.exe"
        } else {
            "bin/python"
        };
        let python = above
            .iter()
            .flat_map(|above| [".venv", "venv"].map(|name| format!("{above}{name}/{program}")))
            .find(|path| folder.join(path).exists());
        let python = match python {
            Some(path) if cfg!(windows) => path.replace('/', "\\"),
            Some(path) => path,
            None => "python".into(),
        };
        return Ok(Found {
            kind,
            start: format!("{python} {start}"),
            ..Found::default()
        });
    }
    if let Ok(package) = serde_json::from_str::<Value>(&read("package.json")) {
        let manager = [
            ("pnpm-lock.yaml", "pnpm"),
            ("yarn.lock", "yarn"),
            ("bun.lock", "bun"),
        ];
        let manager = manager.iter().find(|(file, _)| {
            above
                .iter()
                .any(|above| folder.join(above).join(file).exists())
        });
        let manager = manager.map_or("npm", |(_, name)| name);
        let script = |name: &str| {
            let script = package["scripts"][name].as_str();
            script.map(|_| format!("{manager} run {name}"))
        };
        // In NestJS `start` builds once more.
        let start = script("start:prod")
            .or_else(|| script("start"))
            .or_else(|| Some(format!("node {}", package["main"].as_str()?)))
            .or_else(|| script("dev"));
        // Without these, nothing can tell which lines of the code run. Next.js also rewrites and joins
        // it in a normal build. Older versions of it don't have the option.
        let has_option = above.iter().any(|above| {
            let next = folder.join(format!("{above}node_modules/next/dist/bin/next"));
            fs::read_to_string(next).is_ok_and(|text| text.contains("--debug-prerender"))
        });
        let last = package["scripts"]["build"].as_str().unwrap_or_default();
        let last = last.rsplit("&&").next().unwrap_or_default();
        let mut words = last.split_whitespace();
        let option = match (words.next(), words.next()) {
            (Some("next"), Some("build")) if has_option => Some("--debug-prerender"),
            (Some("tsc"), _) => Some("--sourceMap"),
            (Some("esbuild" | "tsup"), _) => Some("--sourcemap"),
            _ => None,
        };
        let build = script("build").map(|build| match (option, manager) {
            (Some(option), "npm") => format!("{build} -- {option}"),
            (Some(option), _) => format!("{build} {option}"),
            (None, _) => build,
        });
        let variables = database::variables(folder, above);
        let is_set = |name: &&str| variables.contains_key(*name);
        let port_name = PORTS.into_iter().find(is_set).unwrap_or("PORT");
        if let Some(start) = start {
            return Ok(Found {
                kind: NODE,
                build,
                start,
                env: port(port_name),
                ..Found::default()
            });
        }
    }
    bail!(
        "can't tell how the backend in {} starts. Run this in the backend's own folder, or write \
         the file yourself. `backend-checker settings` says how",
        folder.display()
    )
}

/// The framework and the arguments for `python`.
fn find_python(folder: &Path) -> Result<Option<(&'static str, String)>> {
    let app =
        Regex::new(r"(?m)^(\w+)\s*(?::\s*\w+\s*)?=\s*FastAPI\(|^\s*\w+\s*=\s*Flask\(").unwrap();
    let files = git(folder, &["ls-files", "-co", "--exclude-standard", "*.py"])?;
    let mut files: Vec<_> = files.lines().filter(|file| !is_test(file)).collect();
    // Examples and scripts are usually further down than the app.
    files.sort_by_key(|file| (file.matches('/').count(), *file));
    let read = |file: &str| fs::read_to_string(folder.join(file)).unwrap_or_default();
    let is_django =
        |file: &&&str| file.ends_with("manage.py") && read(file).contains("django.core.management");
    if let Some(manage) = files.iter().find(is_django) {
        // The copy is never edited, so it doesn't need the second process that reloads it.
        let start = format!("{manage} runserver {{port}} --noreload");
        return Ok(Some(("a Django app", start)));
    }
    for file in files {
        let text = read(file);
        let Some(app) = app.captures(&text) else {
            continue;
        };
        let (path, module) = match file.strip_prefix("src/") {
            Some(module) => ("src", module),
            None => (".", file),
        };
        let module = module.trim_end_matches(".py").trim_end_matches("/__init__");
        let module = module.replace('/', ".");
        return Ok(Some(match app.get(1) {
            Some(name) => (
                "a FastAPI app",
                format!(
                    "-m uvicorn --app-dir {path} {module}:{} --port {{port}}",
                    name.as_str()
                ),
            ),
            None => {
                let module = if path == "src" {
                    format!("src/{module}")
                } else {
                    module
                };
                (
                    "a Flask app",
                    format!("-m flask --app {module} run --port {{port}}"),
                )
            }
        }));
    }
    Ok(None)
}

impl Found {
    fn to_toml(&self) -> String {
        let quoted = |text: &str| toml::Value::from(text).to_string();
        let mut text = String::from("[app]\n");
        if !self.share.is_empty() {
            text += &format!("share = {}\n", toml::Value::from(self.share.clone()));
        }
        if let Some(build) = &self.build {
            text += &format!("build = {}\n", quoted(build));
        }
        text += &format!("start = {}\n", quoted(&self.start));
        if let Some(openapi) = self.openapi {
            text += &format!("openapi = {}\n", quoted(openapi));
        }
        if !self.env.is_empty() {
            text += "\n[app.env]\n";
        }
        for (name, value) in &self.env {
            text += &format!("{name} = {}\n", quoted(value));
        }
        if let Some(database) = &self.database {
            text += "\n[database]\n";
            let file = database.file.as_ref().map(|file| file.to_string_lossy());
            let lines = [
                ("url", database.url.as_deref()),
                ("copy_to", database.copy_to.as_deref()),
                ("file", file.as_deref()),
            ];
            for (name, value) in lines {
                if let Some(value) = value {
                    text += &format!("{name} = {}\n", quoted(value));
                }
            }
        }
        if let Some(url) = &self.redis {
            text += &format!("\n[redis]\nurl = {}\n", quoted(url));
        }
        text
    }
}
