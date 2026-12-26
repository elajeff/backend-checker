use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use anyhow::{Result, bail};
use regex::Regex;

use crate::checkout::git;
use crate::requests::percent_encode;
use crate::settings::Database as Place;

/// The project's database, and the variables that point the app to its copy.
pub struct Database {
    pub place: Place,
    pub env: BTreeMap<String, String>,
}

pub type Variables = BTreeMap<String, String>;

/// The variables in the project's `.env` files.
pub fn variables(folder: &Path, above: &[String]) -> Variables {
    let mut variables = Variables::new();
    for above in above {
        for name in [".env.local", ".env.development", ".env"] {
            let file = folder.join(above).join(name);
            for (name, value) in read_env(&fs::read_to_string(file).unwrap_or_default()) {
                variables.entry(name).or_insert(value);
            }
        }
    }
    variables
}

/// Looks in the files the app reads the address from.
pub fn find(folder: &Path, above: &[String]) -> Result<Option<Database>> {
    let variables = variables(folder, above);
    if let Some(database) = in_one_variable(&variables)? {
        return Ok(Some(database));
    }
    if let Some(database) = in_several_variables(&variables)? {
        return Ok(Some(database));
    }
    if let Some(database) = in_spring_settings(folder, &variables)? {
        return Ok(Some(database));
    }
    in_sqlite_file(folder, &variables)
}

fn in_one_variable(variables: &Variables) -> Result<Option<Database>> {
    let mut found = variables
        .iter()
        .filter_map(|(name, value)| Some((name, Address::from_url(value)?)));
    let Some((name, address)) = found.next() else {
        return Ok(None);
    };
    let (scheme, user, options) = (&address.scheme, &address.user, &address.options);
    let copy = format!("{scheme}{user}127.0.0.1:{{db_port}}/{{db_name}}{options}");
    Ok(Some(Database {
        place: Place::Url(address.url(name)?),
        env: [(name.clone(), copy)].into(),
    }))
}

/// One for each part, such as `DB_HOST` and `DB_PORT`.
fn in_several_variables(variables: &Variables) -> Result<Option<Database>> {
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
        // MySQL's. Its projects use the same names.
        if port == "3306" {
            continue;
        }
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
        return Ok(Some(Database {
            place: Place::Url(address.url(&port_name)?),
            env: [
                (port_name, "{db_port}".into()),
                (database_name, "{db_name}".into()),
            ]
            .into(),
        }));
    }
    Ok(None)
}

fn in_spring_settings(folder: &Path, variables: &Variables) -> Result<Option<Database>> {
    let files = "src/main/resources/application*";
    let files = git(folder, &["ls-files", "-co", files])?;
    let read = |file| fs::read_to_string(folder.join(file)).unwrap_or_default();
    let texts: Vec<_> = files.lines().map(|file| (file, read(file))).collect();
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
        if let Some(address) = spring_address(text, variables) {
            let options = &address.options;
            let copy = format!("jdbc:postgresql://127.0.0.1:{{db_port}}/{{db_name}}{options}");
            return Ok(Some(Database {
                place: Place::Url(address.url(file)?),
                env: [("SPRING_DATASOURCE_URL".into(), copy)].into(),
            }));
        }
    }
    Ok(None)
}

fn in_sqlite_file(folder: &Path, variables: &Variables) -> Result<Option<Database>> {
    let files = [
        "ls-files",
        "-co",
        "--exclude=node_modules",
        "--exclude=.venv",
        "--exclude=venv",
        "*.db",
        "*.sqlite",
        "*.sqlite3",
    ];
    let files = git(folder, &files)?;
    let is_sqlite = |file: &&str| {
        let mut start = [0; 16];
        let file = File::open(folder.join(file));
        file.and_then(|mut file| file.read_exact(&mut start))
            .is_ok_and(|()| &start == b"SQLite format 3\0")
    };
    let files = files.lines().filter(|file| !file.contains("test"));
    let Some(file) = files
        .filter(is_sqlite)
        .min_by_key(|file| (file.matches('/').count(), *file))
    else {
        return Ok(None);
    };
    // Such as `sqlite:///./app.db`, or `file:./dev.db` for Prisma, which starts in its own folder.
    let address = Regex::new(r"^(sqlite[+\w]*:(?:///)?|file:|)([^?]+)(\?.*)?$").unwrap();
    let copy = |value: &str| {
        let parts = address.captures(value)?;
        let is_same = Path::new(&parts[2]).file_name() == Path::new(file).file_name();
        let options = parts.get(3).map_or("", |part| part.as_str());
        is_same.then(|| format!("{}{{db_file}}{options}", &parts[1]))
    };
    let env: Variables = variables
        .iter()
        .filter_map(|(name, value)| Some((name.clone(), copy(value)?)))
        .collect();
    // Many use SQLite on this machine and PostgreSQL on the server, but then both are in there.
    let uses = |engine| in_django_settings(folder, engine).is_some();
    if env.is_empty() && uses("postg") && !uses("sqlite3") {
        return Ok(None);
    }
    Ok(Some(Database {
        place: Place::File(file.into()),
        env,
    }))
}

/// A file that takes the address from `DATABASE_URL`.
pub fn reads_url(folder: &Path) -> Option<String> {
    let code = ["*.py", "*.js", "*.mjs", "*.ts", "*.prisma"];
    let search = ["grep", "-lw", "DATABASE_URL", "--"];
    let files = git(folder, &[&search[..], &code[..]].concat()).ok()?;
    files.lines().next().map(String::from)
}

/// The file with Django's settings, if it names a database `engine` that starts like this. The
/// address is often written there too, and then no variable can point the app to a copy in PostgreSQL.
pub fn in_django_settings(folder: &Path, engine: &str) -> Option<String> {
    let engine = format!(r#"["']django\.(db|contrib\.gis\.db)\.backends\.{engine}"#);
    let files = git(folder, &["grep", "-lE", &engine, "--", "*.py"]).ok()?;
    files.lines().next().map(String::from)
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
fn spring_address(text: &str, variables: &Variables) -> Option<Address> {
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

fn read_env(text: &str) -> Variables {
    let line = Regex::new(r"^\s*(?:export\s+)?(\w+)\s*=\s*(.*?)\s*$").unwrap();
    let reference = Regex::new(r"\$\{(\w+)\}").unwrap();
    let mut variables = Variables::new();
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
            let address = spring_address(text, &Variables::new()).unwrap();
            let url = address.url("the settings").unwrap();
            assert_eq!(url, "postgresql://app:p%40ss@localhost:5433/shop");
        }
    }
}
