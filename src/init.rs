use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, absolute};
use std::thread;

use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::Value;

use crate::check::ONLY_ONE_STARTED;
use crate::checkout::{self, git};
use crate::record;
use crate::requests::percent_encode;
use crate::settings::Settings;

/// Dependencies and settings that are usually not in Git.
const SHARED: [&str; 6] = [
    "node_modules",
    ".venv",
    "venv",
    ".env",
    ".env.local",
    ".env.development",
];

/// Where FastAPI and springdoc serve their descriptions.
const OPENAPI: [&str; 2] = ["/openapi.json", "/v3/api-docs"];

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
    database: Option<String>,
}

/// Writes a settings file for the backend in the folder of `config`, and starts it once to see if
/// that works.
pub fn init(config: &Path) -> Result<()> {
    if config.exists() {
        bail!("{} already exists", config.display());
    }
    let config = absolute(config)?;
    let folder = config.parent().context("the settings file has no folder")?;
    git(folder, &["rev-parse", "HEAD"])
        .context("backend-checker compares with the last commit, so the project needs one")?;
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
    find_database(folder, &above, &mut found)?;

    println!("Found {}.", found.kind);
    match &found.database {
        Some(url) => println!(
            "Found the database {}.",
            url.rsplit('/').next().unwrap_or_default()
        ),
        None => println!(
            "Found no PostgreSQL database. If the app uses one, add it as [database] before the \
             first check, or the requests change it."
        ),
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
    println!(
        "\
It does. The settings are in {}.

Next, add some requests. Stop your dev server, run this with the port it uses, click through your \
app and press Enter:

  backend-checker record <port>

Or ask your AI to write them. `backend-checker settings` tells it how.

Then run `backend-checker` after an edit, or `backend-checker auto on` to have it run after every \
AI edit.",
        config.display()
    );
    Ok(())
}

/// Runs a copy of the project and not the project itself, to see if something is missing in `share`.
fn try_out(folder: &Path, found: &mut Found) -> Result<()> {
    let mut settings: Settings = toml::from_str(&found.to_toml())?;
    let _lock = checkout::lock(folder)?;
    let files = checkout::snapshot(folder)?;
    let copy = checkout::check_out(folder, &files, &settings.app.share, None)?;
    checkout::build(&settings.app, &copy)?;
    if found.is_jar {
        let jar = find_jar(&copy.join("target")).context("the build left no jar in target")?;
        found.start = format!("java -jar target/{jar}");
        settings.app.start = found.start.clone();
    }
    let database = settings.open_database(folder)?;
    let start = |name| record::start(&settings, database.as_ref(), &copy, name);
    // A check starts the old version twice at once.
    let (first, second) = thread::scope(|scope| {
        let second = scope.spawn(|| start("again"));
        (start("old"), second.join().unwrap())
    });
    let (_copy, app) = match (first, second) {
        (Ok(app), Ok(_)) => app,
        (Err(error), Err(_)) => return Err(error),
        (Err(error), Ok(_)) | (Ok(_), Err(error)) => {
            return Err(error.context(ONLY_ONE_STARTED));
        }
    };
    found.openapi = OPENAPI.into_iter().find(|path| {
        let answer = ureq::get(format!("{}{path}", app.url)).call();
        let text = answer.map(|mut answer| answer.body_mut().read_to_string());
        let description = text.ok().and_then(Result::ok);
        description
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .is_some_and(|value| value["paths"].is_object())
    });
    Ok(())
}

fn find_jar(folder: &Path) -> Option<String> {
    let names = fs::read_dir(folder).ok()?.flatten();
    let mut names = names.map(|entry| entry.file_name().to_string_lossy().into_owned());
    names.find(|name| name.ends_with(".jar"))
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
        if let Some(start) = start {
            return Ok(Found {
                kind: "a Node app",
                build: script("build"),
                start,
                env: port("PORT"),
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
    for file in files {
        let text = fs::read_to_string(folder.join(file)).unwrap_or_default();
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

/// Looks for the database in the files the app reads it from, and points the same variables to the
/// copy.
fn find_database(folder: &Path, above: &[String], found: &mut Found) -> Result<()> {
    let mut variables = HashMap::new();
    for above in above {
        for name in [".env.local", ".env.development", ".env"] {
            let file = folder.join(above).join(name);
            for (name, value) in read_env(&fs::read_to_string(file).unwrap_or_default()) {
                variables.entry(name).or_insert(value);
            }
        }
    }
    let mut names: Vec<_> = variables.keys().cloned().collect();
    names.sort();
    for name in &names {
        if let Some(address) = Address::from_url(&variables[name]) {
            let copy = "127.0.0.1:{db_port}/{db_name}";
            let Address {
                scheme,
                user,
                options,
                ..
            } = &address;
            found
                .env
                .insert(name.clone(), format!("{scheme}{user}{copy}{options}"));
            found.database = Some(address.url(name)?);
            return Ok(());
        }
    }
    // One variable for each part, such as DB_HOST and DB_PORT.
    for start in ["DB_", "DATABASE_", "POSTGRES_", "PG"] {
        let find = |ends: &[&str]| {
            let mut names = ends.iter().map(|end| format!("{start}{end}"));
            names.find_map(|name| Some((variables.get(&name)?.clone(), name)))
        };
        let (Some((port, port_name)), Some((database, database_name))) =
            (find(&["PORT"]), find(&["NAME", "DATABASE", "DB"]))
        else {
            continue;
        };
        let part = |ends: &[&str]| find(ends).map(|(value, _)| value);
        let user = part(&["USER", "USERNAME"]).unwrap_or("postgres".into());
        let password = part(&["PASSWORD", "PASS"]).unwrap_or_default();
        let address = Address {
            scheme: "postgresql://".into(),
            user: login(&user, &password),
            host: part(&["HOST", "SERVER"]).unwrap_or("localhost".into()),
            port: format!(":{port}"),
            database,
            options: String::new(),
        };
        // Other databases use the same names.
        if port == "3306" {
            continue;
        }
        found.database = Some(address.url(&port_name)?);
        found.env.insert(port_name, "{db_port}".into());
        found.env.insert(database_name, "{db_name}".into());
        return Ok(());
    }
    let files = "src/main/resources/application*";
    let files = git(folder, &["ls-files", "-co", files])?;
    let texts: Vec<_> = files
        .lines()
        .map(|file| {
            (
                file,
                fs::read_to_string(folder.join(file)).unwrap_or_default(),
            )
        })
        .collect();
    let active: String = texts
        .iter()
        .filter(|(file, _)| file.contains("/application."))
        .flat_map(|(_, text)| text.lines())
        .filter(|line| line.contains("active"))
        .collect();
    for (file, text) in &texts {
        // `application-dev.yml` only counts if the profile `dev` is on.
        let name = file.rsplit('/').next().unwrap_or_default();
        let profile = name.split('.').next().unwrap_or_default();
        let profile = profile.strip_prefix("application-");
        if profile.is_some_and(|profile| !active.contains(profile)) {
            continue;
        }
        if let Some(address) = spring_address(text, &variables) {
            let name = "SPRING_DATASOURCE_URL";
            let url = format!(
                "jdbc:postgresql://127.0.0.1:{{db_port}}/{{db_name}}{}",
                address.options
            );
            found.env.insert(name.into(), url);
            found.database = Some(address.url(file)?);
            return Ok(());
        }
    }
    Ok(())
}

struct Address {
    scheme: String,
    /// With the password and the `@`.
    user: String,
    host: String,
    /// With the colon.
    port: String,
    database: String,
    /// With the question mark.
    options: String,
}

impl Address {
    fn from_url(url: &str) -> Option<Self> {
        let parts = Regex::new(
            r"^(postgres(?:ql)?(?:\+\w+)?://)([^@/]*@)?([^:/?@]*)(:\d+)?/([^?]+)(\?.*)?$",
        );
        let parts = parts.unwrap().captures(url)?;
        let part = |index| {
            parts
                .get(index)
                .map_or("", |part| part.as_str())
                .to_string()
        };
        Some(Self {
            scheme: part(1),
            user: part(2),
            host: part(3),
            port: part(4),
            database: part(5),
            options: part(6),
        })
    }

    /// `place` is where the address comes from.
    fn url(&self, place: &str) -> Result<String> {
        let Self {
            user,
            host,
            port,
            database,
            ..
        } = self;
        if !["localhost", "127.0.0.1"].contains(&host.as_str()) {
            bail!(
                "the database in {place} runs on {host}, and backend-checker needs one on this machine"
            );
        }
        Ok(format!("postgresql://{user}{host}{port}/{database}"))
    }
}

fn login(user: &str, password: &str) -> String {
    format!("{}:{}@", percent_encode(user), percent_encode(password))
}

/// Reads `.properties` and YAML, where a value is often `${NAME:default}`.
fn spring_address(text: &str, variables: &HashMap<String, String>) -> Option<Address> {
    let url = Regex::new(
        r#"(?m)^[^#\n]*jdbc:postgresql://([^:/?\s]+)(:\d+)?/([^?\s"'}]+)(\?[^\s"'}]*)?"#,
    );
    let url = url.unwrap().captures(text)?;
    let after = |name: &str| {
        let line =
            format!(r#"(?m)^\s*(?:spring\.datasource\.)?{name}\s*[=:]\s*["']?(.*?)["']?\s*$"#);
        let line = Regex::new(&line).unwrap().captures(text)?;
        let value = line[1].to_string();
        let Some(inside) = value
            .strip_prefix("${")
            .and_then(|rest| rest.strip_suffix('}'))
        else {
            return Some(value);
        };
        let (name, default) = inside.split_once(':').unwrap_or((inside, ""));
        Some(variables.get(name).cloned().unwrap_or(default.into()))
    };
    let part = |index| url.get(index).map_or("", |part| part.as_str()).to_string();
    Some(Address {
        scheme: "jdbc:postgresql://".into(),
        user: login(&after("username")?, &after("password").unwrap_or_default()),
        host: part(1),
        port: part(2),
        database: part(3),
        options: part(4),
    })
}

fn read_env(text: &str) -> HashMap<String, String> {
    let line = Regex::new(r"^\s*(?:export\s+)?(\w+)\s*=\s*(.*?)\s*$").unwrap();
    let reference = Regex::new(r"\$\{(\w+)\}").unwrap();
    let mut variables = HashMap::<String, String>::new();
    // Values can use others from further down.
    let mut raw = Vec::new();
    for line in text.lines().filter_map(|text| line.captures(text)) {
        let value = &line[2];
        let quote = value.chars().next().filter(|c| ['"', '\''].contains(c));
        let value = match quote {
            Some(quote) => value[1..].split(quote).next().unwrap_or_default(),
            None => value.split(" #").next().unwrap_or_default().trim_end(),
        };
        variables.insert(line[1].into(), value.into());
        raw.push((line[1].to_string(), value.to_string()));
    }
    for (name, value) in raw {
        let value = reference.replace_all(&value, |found: &regex::Captures| {
            variables.get(&found[1]).cloned().unwrap_or_default()
        });
        variables.insert(name, value.into());
    }
    variables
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
        if let Some(url) = &self.database {
            text += &format!("\n[database]\nurl = {}\n", quoted(url));
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_addresses_from_env_files() {
        let text = "export PASSWORD='a#b' # local\nDATABASE_URL=\"postgresql+psycopg://app:${PASSWORD}@localhost/shop?schema=public\"\n";
        let address = Address::from_url(&read_env(text)["DATABASE_URL"]).unwrap();
        assert_eq!(
            address.url(".env").unwrap(),
            "postgresql://app:a#b@localhost/shop"
        );
        assert_eq!(address.options, "?schema=public");
        let shared = Address::from_url("postgres://app@db.example.com:5432/shop").unwrap();
        assert!(shared.url(".env").is_err());
        assert!(Address::from_url("mysql://app@localhost/shop").is_none());
    }

    #[test]
    fn reads_addresses_from_spring_settings() {
        let properties = "spring.datasource.url=${DB_URL:jdbc:postgresql://localhost:5433/shop}\nspring.datasource.username=${DB_USER:app}\nspring.datasource.password=p@ss\n";
        let yaml = "spring:\n  datasource:\n    url: \"jdbc:postgresql://localhost:5433/shop\"\n    username: app\n    password: p@ss\n";
        for text in [properties, yaml] {
            let address = spring_address(text, &HashMap::new()).unwrap();
            let url = address.url("the settings").unwrap();
            assert_eq!(url, "postgresql://app:p%40ss@localhost:5433/shop");
        }
    }
}
