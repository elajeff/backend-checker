use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use anyhow::Result;
use regex::Regex;

use crate::checkout::git;
use crate::edits::is_test;
use crate::requests::percent_encode;
use crate::settings::Database as Place;

/// Where `init` puts the copies of an online database. Only the server that `supabase start` runs
/// has the logins and extensions of an online one from Supabase.
pub const PLAIN: &str = "postgresql://postgres:postgres@127.0.0.1:55432";
pub const SUPABASE: &str = "postgresql://supabase_admin:postgres@127.0.0.1:54322";
/// The same for MySQL and MariaDB. In memory, since they're slow to write a database to disk.
pub const MYSQL: &str = "mysql://root:root@127.0.0.1:53306";

/// The start of an engine's name in Django, and what goes into the settings for it.
pub const DJANGO: [[&str; 4]; 2] = [
    ["postg", "PostgreSQL", "postgresql", "5432"],
    ["mysql", "MySQL", "mysql", "3306"],
];

/// The project's database, and the variables that point the app to its copy.
pub struct Database {
    pub place: Place,
    pub env: BTreeMap<String, String>,
    /// Variables with the address of a database that isn't copied.
    pub others: Vec<String>,
}

impl Database {
    /// Without the server.
    fn name(&self) -> &str {
        let url = self.place.url.as_deref().unwrap_or_default();
        url.rsplit('/').next().unwrap_or_default()
    }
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

/// Where the project names a database that the requests of a check would change, since there's no copy
/// of it. `set` are the variables the settings already point somewhere else.
pub fn without_copy(
    folder: &Path,
    above: &[String],
    copied: Option<&Place>,
    set: &Variables,
) -> Result<Option<String>> {
    let has_mysql = copied.is_some_and(Place::is_mysql);
    let mut kinds = String::from("mongodb|sqlserver|mssql|oracle|libsql");
    if !has_mysql {
        kinds += "|mysql2?|mariadb";
    }
    if copied.is_none() || has_mysql {
        kinds += "|postgres(ql)?";
    }
    let url = Regex::new(&format!(r"^(jdbc:)?({kinds})[+:]")).unwrap();
    let part = Regex::new(r"^(DB|DATABASE|MYSQL|MARIADB|MONGO(DB)?)_").unwrap();
    let value = match has_mysql {
        true => r"^(mongodb|27017)$",
        false => r"^(mysql2?|mariadb|mongodb|3306|27017)$",
    };
    let value = Regex::new(value).unwrap();
    // Such as `TEST_DATABASE_URL`, or the one Prisma needs for migrations.
    let is_other = |name: &str| name.contains("TEST") || name.contains("SHADOW");
    let variables = variables(folder, above)
        .into_iter()
        .filter(|(name, _)| !set.contains_key(name) && !is_other(name));
    let variables: Variables = variables.collect();
    let named = variables
        .iter()
        .find(|(name, text)| url.is_match(text) || part.is_match(name) && value.is_match(text));
    if let Some((name, _)) = named {
        return Ok(Some(name.clone()));
    }
    let in_spring = Regex::new(&format!(
        r"(?m)^[^#\n]*(jdbc:({kinds}):|mongodb(\+srv)?://)"
    ))
    .unwrap();
    let is_set = set.keys().any(|name| name.starts_with("SPRING_"));
    if !is_set
        && spring_settings(folder)?
            .iter()
            .any(|text| in_spring.is_match(text))
    {
        return Ok(Some("Spring's settings".into()));
    }
    Ok(match copied {
        Some(_) => None,
        None => in_django_settings(folder, "(mysql|oracle)"),
    })
}

/// Looks in the files the app reads the address from.
pub fn find(folder: &Path, above: &[String]) -> Result<Option<Database>> {
    let variables = variables(folder, above);
    let mut found = in_urls(&variables);
    found.extend(in_several_variables(&variables));
    found.extend(in_spring_settings(folder, &variables)?);
    match join(found) {
        Some(database) => Ok(Some(database)),
        None => in_sqlite_file(folder, &variables),
    }
}

/// Takes the first one, and points every variable with the same database to its copy. The host can
/// be another one, since many online databases have one for a pooler and one without it.
fn join(found: Vec<Database>) -> Option<Database> {
    let mut found = found.into_iter();
    let mut database = found.next()?;
    for other in found {
        let is_same =
            other.name() == database.name() && other.place.is_mysql() == database.place.is_mysql();
        match is_same {
            true => database.env.extend(other.env),
            false => database.others.extend(other.env.into_keys()),
        }
    }
    Some(database)
}

/// One for each variable, such as `DATABASE_URL` and `DIRECT_URL`.
fn in_urls(variables: &Variables) -> Vec<Database> {
    let urls = variables.iter();
    let urls = urls.filter_map(|(name, value)| Some((name, Address::from_url(value)?)));
    let mut urls: Vec<_> = urls.collect();
    // The others are often for tests or for another service.
    urls.sort_by_key(|(name, _)| *name != "DATABASE_URL");
    // They all go to the copy of the first one.
    let user = match urls.first() {
        Some((_, first)) => first.user_of_copy(),
        None => String::new(),
    };
    let database = |(name, address): (&String, Address)| {
        let (scheme, options) = (&address.scheme, address.options_of_copy());
        let copy = format!("{scheme}{user}127.0.0.1:{{db_port}}/{{db_name}}{options}");
        Database {
            place: address.place(),
            env: [(name.clone(), copy)].into(),
            others: Vec::new(),
        }
    };
    urls.into_iter().map(database).collect()
}

/// One for each part, such as `DB_HOST` and `DB_PORT`.
fn in_several_variables(variables: &Variables) -> Option<Database> {
    for start in ["DB_", "DATABASE_", "POSTGRES_", "PG", "MYSQL_", "MARIADB_"] {
        let find = |ends: &[&str]| {
            let mut names = ends.iter().map(|end| format!("{start}{end}"));
            names.find_map(|name| Some((variables.get(&name)?.clone(), name)))
        };
        let (Some((port, port_name)), Some((database, database_name))) =
            (find(&["PORT"]), find(&["NAME", "DATABASE", "DB"]))
        else {
            continue;
        };
        // Projects with MySQL use the same names.
        let kind = find(&["CONNECTION", "TYPE", "DIALECT", "DRIVER", "CLIENT"]);
        let kind = kind.map(|(value, _)| value).unwrap_or(start.to_lowercase());
        let is_mysql = port == "3306" || kind.contains("mysql") || kind.contains("mariadb");
        let (scheme, usual_user) = match is_mysql {
            true => ("mysql://", "root"),
            false => ("postgresql://", "postgres"),
        };
        let (host, user) = (find(&["HOST", "SERVER"]), find(&["USER", "USERNAME"]));
        let password = find(&["PASSWORD", "PASS"]);
        let value = |part: &Option<(String, String)>, default: &str| {
            let value = part.as_ref().map(|(value, _)| value.clone());
            value.unwrap_or(default.into())
        };
        let address = Address {
            scheme: scheme.into(),
            user: login(&value(&user, usual_user), &value(&password, "")),
            host: value(&host, "localhost"),
            port: format!(":{port}"),
            database,
            options: String::new(),
        };
        let mut env = Variables::from([
            (port_name, "{db_port}".into()),
            (database_name, "{db_name}".into()),
        ]);
        // Many drivers for MySQL take `localhost` for a socket and ignore the port.
        let host = host.filter(|_| is_mysql || address.is_online());
        let mut copy = vec![(host, "127.0.0.1")];
        if address.needs_server() {
            let (name, secret) = address.copy_login();
            copy.extend([(user, name), (password, secret)]);
        }
        let named = copy
            .into_iter()
            .filter_map(|(part, value)| Some((part?.1, value.into())));
        env.extend(named);
        return Some(Database {
            place: address.place(),
            env,
            others: Vec::new(),
        });
    }
    None
}

/// The texts of Spring's settings files.
pub fn spring_settings(folder: &Path) -> Result<Vec<String>> {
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
    let is_used = |file: &str| {
        // `application-dev.yml` only counts if the profile `dev` is on.
        let name = file.rsplit('/').next().unwrap_or_default();
        let profile = name.split('.').next().unwrap_or_default();
        let profile = profile.strip_prefix("application-");
        profile.is_none_or(|profile| active.contains(profile))
    };
    let used = texts.into_iter().filter(|(file, _)| is_used(file));
    Ok(used.map(|(_, text)| text).collect())
}

fn in_spring_settings(folder: &Path, variables: &Variables) -> Result<Option<Database>> {
    for text in spring_settings(folder)? {
        if let Some(address) = spring_address(&text, variables) {
            let options = address.options_of_copy();
            let copy = format!(
                "{}127.0.0.1:{{db_port}}/{{db_name}}{options}",
                address.scheme
            );
            let mut env = Variables::from([("SPRING_DATASOURCE_URL".into(), copy)]);
            if address.needs_server() {
                let (name, secret) = address.copy_login();
                env.insert("SPRING_DATASOURCE_USERNAME".into(), name.into());
                env.insert("SPRING_DATASOURCE_PASSWORD".into(), secret.into());
            }
            return Ok(Some(Database {
                place: address.place(),
                env,
                others: Vec::new(),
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
    let is_for_tests =
        |file: &str| is_test(file) || file.rsplit('/').next().unwrap().contains("test");
    let files = files.lines().filter(|file| !is_for_tests(file));
    let Some(file) = files
        .filter(is_sqlite)
        .min_by_key(|file| (file.matches('/').count(), *file))
    else {
        return Ok(None);
    };
    let mut variables = variables.clone();
    let in_spring = Regex::new(r#"(?m)^[^#\n]*(jdbc:sqlite:[^\s"'}]+)"#).unwrap();
    for text in spring_settings(folder)? {
        if let Some(url) = in_spring.captures(&text) {
            // This variable goes before Spring's own files.
            let name = "SPRING_DATASOURCE_URL".into();
            variables.entry(name).or_insert(url[1].into());
        }
    }
    // Such as `sqlite:///./app.db`, or `file:./dev.db` for Prisma, which starts in its own folder.
    let address = Regex::new(r"^((?:jdbc:)?sqlite[+\w]*:(?:///)?|file:|)([^?]+)(\?.*)?$").unwrap();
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
        place: Place {
            file: Some(file.into()),
            ..Place::default()
        },
        env,
        others: Vec::new(),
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
            r"^((?:postgres(?:ql)?|mysql2?|mariadb)(?:\+\w+)?://)([^@/]*@)?([^:/?@]*)(:\d+)?/([^?]+)(\?.*)?$",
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

    fn is_online(&self) -> bool {
        !["localhost", "127.0.0.1", ""].contains(&self.host.as_str())
    }

    fn is_mysql(&self) -> bool {
        self.scheme.contains("mysql") || self.scheme.contains("mariadb")
    }

    /// Whether the copies go to another server. The usual login of an app can't create databases in
    /// MySQL, only `root` can.
    fn needs_server(&self) -> bool {
        let is_root = self.user.starts_with("root:") || self.user == "root@";
        self.is_online() || self.is_mysql() && !is_root
    }

    /// How the app signs in to that server.
    fn copy_login(&self) -> (&str, &str) {
        match self.is_mysql() {
            true => ("root", "root"),
            false => ("postgres", "postgres"),
        }
    }

    fn user_of_copy(&self) -> String {
        let (name, secret) = self.copy_login();
        match self.needs_server() {
            true => login(name, secret),
            false => self.user.clone(),
        }
    }

    /// Without the ones about encryption, which a check can't offer the app.
    fn options_of_copy(&self) -> String {
        let options = self.options.trim_start_matches('?').split('&');
        let is_encryption = |option: &&str| {
            let names = ["ssl", "useSSL", "requireSSL", "channel_binding"];
            names.iter().any(|name| option.starts_with(name))
        };
        let options: Vec<_> = options.filter(|option| !is_encryption(option)).collect();
        match options.join("&") {
            options if options.is_empty() => options,
            options => format!("?{options}"),
        }
    }

    fn place(&self) -> Place {
        let Self {
            user,
            host,
            port,
            database,
            ..
        } = self;
        let is_supabase = [".supabase.co", ".supabase.com"]
            .iter()
            .any(|end| host.ends_with(end));
        // `pg_dump` needs a connection of its own, and on 6543 Supabase lends them out by transaction.
        let port = match port.as_str() {
            ":6543" if is_supabase => ":5432",
            port => port,
        };
        // In Supabase on this machine `postgres` isn't allowed to copy everything.
        let user = match user.strip_prefix("postgres:") {
            Some(password) if port == ":54322" => format!("supabase_admin:{password}"),
            _ => user.clone(),
        };
        let (scheme, copy_to) = match self.is_mysql() {
            true => ("mysql", MYSQL),
            false if is_supabase => ("postgresql", SUPABASE),
            false => ("postgresql", PLAIN),
        };
        Place {
            url: Some(format!("{scheme}://{user}{host}{port}/{database}")),
            copy_to: self.needs_server().then(|| copy_to.into()),
            file: None,
        }
    }
}

pub fn login(user: &str, password: &str) -> String {
    format!("{}:{}@", percent_encode(user), percent_encode(password))
}

/// Reads `.properties` and YAML, where a value is often `${NAME:default}`.
fn spring_address(text: &str, variables: &Variables) -> Option<Address> {
    let url = Regex::new(
        r#"(?m)^[^#\n]*(jdbc:(?:postgresql|mysql|mariadb)://)([^:/?\s]+)(:\d+)?/([^?\s"'}]+)(\?[^\s"'}]*)?"#,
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
        scheme: part(1),
        user: login(&after("username")?, &after("password").unwrap_or_default()),
        host: part(2),
        port: part(3),
        database: part(4),
        options: part(5),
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
            address.place().url.unwrap(),
            "postgresql://app:a#b@localhost/shop"
        );
        assert_eq!(address.options, "?schema=public");
        assert!(Address::from_url("mongodb://app@localhost/shop").is_none());
    }

    #[test]
    fn finds_mysql() {
        let text = "DB_CONNECTION=mysql\nDB_HOST=localhost\nDB_PORT=3307\nDB_DATABASE=shop\nDB_USERNAME=root\nDB_PASSWORD=\n";
        let database = in_several_variables(&read_env(text)).unwrap();
        let url = "mysql://root:@localhost:3307/shop";
        assert_eq!(database.place.url.unwrap(), url);
        assert_eq!(database.place.copy_to, None);
        let env = "DB_HOST=127.0.0.1\nDB_PORT={db_port}\nDB_DATABASE={db_name}\n";
        assert_eq!(database.env, read_env(env));

        // Only `root` can create a database for the copy.
        let text = "DATABASE_URL=mysql+pymysql://app:x@localhost/shop?charset=utf8mb4&ssl_ca=a\n";
        let database = join(in_urls(&read_env(text))).unwrap();
        assert_eq!(database.place.url.unwrap(), "mysql://app:x@localhost/shop");
        assert_eq!(database.place.copy_to.unwrap(), MYSQL);
        let copy = "mysql+pymysql://root:root@127.0.0.1:{db_port}/{db_name}?charset=utf8mb4";
        assert_eq!(database.env["DATABASE_URL"], copy);
    }

    #[test]
    fn copies_an_online_database_to_this_machine() {
        let text = "DB_HOST=aws-0-eu.pooler.supabase.com\nDB_PORT=6543\nDB_USER=postgres.abc\nDB_PASSWORD=x\nDB_NAME=postgres\n";
        let database = in_several_variables(&read_env(text)).unwrap();
        let url = "postgresql://postgres.abc:x@aws-0-eu.pooler.supabase.com:5432/postgres";
        assert_eq!(database.place.url.unwrap(), url);
        assert_eq!(database.place.copy_to.unwrap(), SUPABASE);
        let env = "DB_HOST=127.0.0.1\nDB_PORT={db_port}\nDB_USER=postgres\nDB_PASSWORD=postgres\nDB_NAME={db_name}\n";
        assert_eq!(database.env, read_env(env));

        let text = "DATABASE_URL=postgresql://o:x@ep-a.neon.tech/shop?sslmode=require&connect_timeout=5&channel_binding=require\n";
        let database = join(in_urls(&read_env(text))).unwrap();
        assert_eq!(database.place.copy_to.unwrap(), PLAIN);
        let copy = "postgresql://postgres:postgres@127.0.0.1:{db_port}/{db_name}?connect_timeout=5";
        assert_eq!(database.env["DATABASE_URL"], copy);
    }

    #[test]
    fn points_every_address_of_the_database_to_the_copy() {
        let text = "ANALYTICS_URL=postgresql://a:a@localhost/events\nDATABASE_URL=postgresql://o:x@localhost/shop\nDIRECT_URL=postgres://o:x@db.example.com/shop?a=1\n";
        let database = join(in_urls(&read_env(text))).unwrap();
        let url = "postgresql://o:x@localhost/shop";
        assert_eq!(database.place.url.as_deref(), Some(url));
        let env = "DATABASE_URL=postgresql://o:x@127.0.0.1:{db_port}/{db_name}\nDIRECT_URL=postgres://o:x@127.0.0.1:{db_port}/{db_name}?a=1\n";
        assert_eq!(database.env, read_env(env));
        assert_eq!(database.others, ["ANALYTICS_URL"]);
    }

    #[test]
    fn points_spring_to_the_copy_of_its_sqlite_file() {
        let folder = std::env::temp_dir().join("backend-checker-spring-sqlite");
        let resources = folder.join("src/main/resources");
        fs::create_dir_all(&resources).unwrap();
        let settings = "spring.datasource.url=jdbc:sqlite:shop.db?foreign_keys=on\n";
        fs::write(resources.join("application.properties"), settings).unwrap();
        fs::write(folder.join("shop.db"), "SQLite format 3\0").unwrap();
        git(&folder, &["init", "--quiet"]).unwrap();
        let database = find(&folder, &[]).unwrap().unwrap();
        fs::remove_dir_all(&folder).unwrap();
        let url = "jdbc:sqlite:{db_file}?foreign_keys=on";
        assert_eq!(database.env["SPRING_DATASOURCE_URL"], url);
    }

    #[test]
    fn reads_addresses_from_spring_settings() {
        let properties = "spring.datasource.url=${DB_URL:jdbc:postgresql://localhost:5433/shop}\nspring.datasource.username=${DB_USER:app}\nspring.datasource.password=p@ss\n";
        let yaml = "spring:\n  datasource:\n    url: \"jdbc:postgresql://localhost:5433/shop\"\n    username: app\n    password: p@ss\n";
        for text in [properties, yaml] {
            for kind in ["postgresql", "mysql"] {
                let text = text.replace("postgresql", kind);
                let address = spring_address(&text, &Variables::new()).unwrap();
                let url = address.place().url.unwrap();
                assert_eq!(url, format!("{kind}://app:p%40ss@localhost:5433/shop"));
            }
        }
    }
}
