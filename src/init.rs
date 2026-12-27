mod database;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, absolute};
use std::thread;

use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::Value;

use crate::check::ONLY_ONE_STARTED;
use crate::checkout::{self, git};
use crate::edits::Lines;
use crate::routes;
use crate::run::Version;
use crate::settings::{Database, Settings};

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

/// What goes into the settings file.
#[derive(Default)]
struct Found {
    kind: &'static str,
    share: Vec<String>,
    build: Option<String>,
    start: String,
    /// The jar's name often contains the version, so it's looked up after the build.
    is_jar: bool,
    openapi: Option<&'static str>,
    env: BTreeMap<String, String>,
    database: Option<Database>,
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
    // The folder itself and the ones above it in the repository, as `""`, `"../"` and so on.
    let to_top = git(folder, &["rev-parse", "--show-cdup"])?;
    let above: Vec<_> = (0..=to_top.matches("../").count())
        .map(|count| "../".repeat(count))
        .collect();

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
                let start = match copy_to == database::SUPABASE {
                    true => "supabase start",
                    false => {
                        "docker run -d -e POSTGRES_PASSWORD=postgres -p 127.0.0.1:55432:5432 postgres:18"
                    }
                };
                println!(
                    "\
It's online. A check only reads it, with pg_dump, and puts the copies into a PostgreSQL on this \
machine. If that isn't running yet, start it with this, or put another one into `copy_to`:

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
        None if let Some(file) = database::in_django_settings(folder, "postg") => println!(
            "\
{file} uses PostgreSQL, but no .env file has the address. Until the copy gets its own database, \
requests change yours. Let that file read the name and the port from the environment:

  'NAME': os.environ.get('DB_NAME', '...'),
  'PORT': os.environ.get('DB_PORT', '5432'),

Then add this to backend-checker.toml, with your own login and name in the url:

  [app.env]
  DB_NAME = \"{{db_name}}\"
  DB_PORT = \"{{db_port}}\"

  [database]
  url = \"postgresql://user:password@localhost:5432/name\"
"
        ),
        None => println!(
            "Found no PostgreSQL or SQLite database. If the app uses one, add it as [database] \
             before the first check, or the requests change it."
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
    let services = find_services(folder)?;
    if !services.is_empty() {
        println!(
            "\
Found {}. A check holds back emails and calls that change something at another service. The app \
gets an empty answer, as if it had worked. If it needs the real one, such as to sign in, add this \
to backend-checker.toml with the name of the service. Then its calls are really sent, at least \
three times in every check, so use a test account:

  [app]
  let_through = [\"api.example.com\"]
",
            services.join(", ")
        );
    }
    println!("Building and starting a copy, to see if that works.");
    let result = try_out(folder, &mut found);
    fs::write(&config, found.to_toml())?;
    result.with_context(|| {
        format!(
            "wrote {}, but the app doesn't start with it yet",
            config.display()
        )
    })?;
    println!("It does. The settings are in {}.\n", config.display());
    let mut next = "Next, add some requests.";
    // Without a copy of the database they'd change the one the app uses.
    if found.openapi.is_some() && found.database.is_some() && others.is_empty() {
        println!("Trying the routes the app describes, to write the first requests.");
        match routes::add_requests(&config) {
            Ok(0) => {}
            Ok(_) => next = "\nLook through them, and add what's missing.",
            Err(error) => println!("That didn't work: {error:#}\n"),
        }
    }
    println!(
        "\
{next} Stop your dev server, run this with the port it uses, click through your app and press Enter:

  backend-checker record <port>

Or ask your AI to write them. `backend-checker settings` tells it how.

Then run `backend-checker` after an edit, or `backend-checker auto on` to have it run after every \
AI edit."
    );
    Ok(())
}

/// Runs a copy of the project and not the project itself, to see if something is missing in `share`.
fn try_out(folder: &Path, found: &mut Found) -> Result<()> {
    let mut settings: Settings = toml::from_str(&found.to_toml())?;
    let _lock = checkout::lock(folder)?;
    let files = checkout::snapshot(folder)?;
    let copy = checkout::check_out(folder, &files, &settings.app.share, &[])?;
    checkout::build(&settings.app, &copy)?;
    if found.is_jar {
        let jar = find_jar(&copy.join("target")).context("the build left no jar in target")?;
        found.start = format!("java -jar target/{jar}");
        settings.app.start = found.start.clone();
    }
    let database = settings.open_database(folder)?;
    let nothing = Lines::new();
    let start = |name| Version::start(&settings, database.as_ref(), &copy, name, &nothing);
    // A check starts the old version twice at once.
    let (first, second) = thread::scope(|scope| {
        let second = scope.spawn(|| start("again"));
        (start("old"), second.join().unwrap())
    });
    let version = match (first, second) {
        (Ok(version), Ok(_)) => version,
        (Err(error), Err(_)) => return Err(error),
        (Err(error), Ok(_)) | (Ok(_), Err(error)) => {
            return Err(error.context(ONLY_ONE_STARTED));
        }
    };
    found.openapi = OPENAPI.into_iter().find(|path| {
        let text = version.session.get(path).unwrap_or_default();
        serde_json::from_str::<Value>(&text).is_ok_and(|value| value["paths"].is_object())
    });
    Ok(())
}

fn find_jar(folder: &Path) -> Option<String> {
    let names = fs::read_dir(folder).ok()?.flatten();
    let mut names = names.map(|entry| entry.file_name().to_string_lossy().into_owned());
    names.find(|name| name.ends_with(".jar"))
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

    if read("pom.xml").contains("spring-boot") {
        // The jar of the last version stays there under its own name, and `start` would still run it.
        let without_jar = match cfg!(windows) {
            true => "del /q target\\*.jar 2>nul &",
            false => "rm -f target/*.jar;",
        };
        // `cmd` needs the backslash, and `sh` doesn't look in the current folder by itself.
        let maven = match cfg!(windows) {
            true if folder.join("mvnw.cmd").exists() => ".\\mvnw.cmd",
            false if folder.join("mvnw").exists() => "./mvnw",
            _ => "mvn",
        };
        return Ok(Found {
            kind: "a Spring Boot app built with Maven",
            build: Some(format!("{without_jar} {maven} -q -DskipTests package")),
            start: "java -jar target/app.jar".into(),
            is_jar: true,
            env: port("SERVER_PORT"),
            ..Found::default()
        });
    }
    if (read("build.gradle") + &read("build.gradle.kts")).contains("org.springframework.boot") {
        // In a project with several parts it's in the folder above.
        let wrapper = |name: &str| {
            let mut paths = above.iter().map(|above| format!("{above}{name}"));
            paths.find(|path| folder.join(path).exists())
        };
        // Without a name in `settings.gradle`, the jar is named after the folder, and the copy is in
        // another one.
        let build = match cfg!(windows) {
            true => {
                let gradle = wrapper("gradlew.bat").map_or("gradle".into(), |path| {
                    format!(".\\{}", path.replace('/', "\\"))
                });
                format!(
                    "del /q build\\libs\\*.jar 2>nul & {gradle} -q bootJar && ren build\\libs\\*.jar app.jar"
                )
            }
            false => {
                let gradle = wrapper("gradlew").map_or("gradle".into(), |path| format!("./{path}"));
                format!(
                    "rm -f build/libs/*.jar; {gradle} -q bootJar && mv build/libs/*.jar build/libs/app.jar"
                )
            }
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
        // Next.js rewrites and joins the code in a normal build, and then nothing can tell which
        // lines run. Older versions don't have the option.
        let builds_next = package["scripts"]["build"].as_str().is_some_and(|build| {
            let last = build.rsplit("&&").next().unwrap_or_default();
            last.trim().starts_with("next build")
        });
        let has_option = above.iter().any(|above| {
            let next = folder.join(format!("{above}node_modules/next/dist/bin/next"));
            fs::read_to_string(next).is_ok_and(|text| text.contains("--debug-prerender"))
        });
        let build = script("build").map(|build| match (builds_next && has_option, manager) {
            (true, "npm") => build + " -- --debug-prerender",
            (true, _) => build + " --debug-prerender",
            (false, _) => build,
        });
        let variables = database::variables(folder, above);
        let is_set = |name: &&str| variables.contains_key(*name);
        let port_name = PORTS.into_iter().find(is_set).unwrap_or("PORT");
        if let Some(start) = start {
            return Ok(Found {
                kind: "a Node app",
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
    let mut files: Vec<_> = files
        .lines()
        .filter(|file| !file.contains("test"))
        .collect();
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
        text
    }
}
