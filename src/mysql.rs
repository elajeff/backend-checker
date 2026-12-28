pub mod proxy;

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::{LazyLock, Mutex};
use std::thread;

use anyhow::{Context, Result, bail};
use percent_encoding::percent_decode_str;
use regex::Regex;
use regex::bytes;

use crate::app::is_used;
use crate::database::{container, copy_name, id_of, is_local, reason};

/// A copy of a MySQL or MariaDB database. The server can't copy one by itself, so it's read once and
/// written for every version.
pub struct Server {
    /// Where the copies go.
    server: Address,
    pub name: String,
    id: u64,
    /// The statements that make the copy.
    data: Vec<u8>,
    /// Such as `CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci`.
    character_set: String,
    copies: Mutex<Vec<String>>,
}

#[derive(Clone)]
struct Address {
    user: String,
    password: String,
    host: String,
    port: u16,
    database: String,
}

impl Server {
    /// The copies are made on the server of `copy_to`, or next to the original.
    pub fn open(url: &str, copy_to: Option<&str>, project: &Path) -> Result<Self> {
        let original = Address::parse(url).context("can't use the database url")?;
        let name = original.database.clone();
        if name.is_empty() {
            bail!("the database url has no database name");
        }
        let mut server = match copy_to {
            Some(url) => Address::parse(url).context("can't use copy_to")?,
            None => original.clone(),
        };
        if !is_local(&server.host) {
            bail!(
                "\
the database runs on another machine, and the copies need a MySQL or MariaDB on this one. Add its \
address to [database], such as `copy_to = \"mysql://root:root@localhost:3306\"`. The original is only \
read"
            );
        }
        for server in [&original, &server] {
            if is_local(&server.host) && !is_used(server.port) {
                bail!("can't connect to MySQL on port {}", server.port);
            }
        }
        server.database.clear();
        // The tools next to the server can read everything it has.
        let near = if is_local(&original.host) {
            &original
        } else {
            &server
        };
        let data = original
            .run(near, "dump", &DUMP, b"")
            .with_context(|| format!("can't copy {name}"))?;
        let question = "SELECT CONCAT('CHARACTER SET ', @@character_set_database, ' COLLATE ', \
                        @@collation_database)";
        let answer = original.run(near, "", &["-N", "-e", question], b"")?;
        Ok(Self {
            server,
            id: id_of(project),
            data: without_original(&data, &name),
            character_set: String::from_utf8_lossy(&answer).trim().into(),
            copies: Mutex::default(),
            name,
        })
    }

    /// Makes a copy for one version and returns its name. If the version ran before, that copy goes.
    pub fn copy(&self, version: &str) -> Result<String> {
        let copy = copy_name(&self.name, version, self.id);
        let name = quoted(&copy);
        let start = format!(
            "DROP DATABASE IF EXISTS {name}; CREATE DATABASE {name} {}; USE {name};\n",
            self.character_set
        );
        let written = self.on_server(&[], &[start.as_bytes(), &self.data].concat());
        if let Err(error) = written {
            // Only a part of it can be there.
            let _ = self.delete(&[&copy]);
            return Err(error).with_context(|| {
                format!(
                    "can't write a copy of {}. The login needs the right to create databases, as `root` \
                     has. A server just for the copies can be put into `copy_to`",
                    self.name
                )
            });
        }
        let mut copies = self.copies.lock().unwrap();
        copies.retain(|other| *other != copy);
        copies.push(copy.clone());
        Ok(copy)
    }

    pub fn port(&self) -> u16 {
        self.server.port
    }

    fn delete(&self, copies: &[&str]) -> Result<()> {
        let drops: String = copies
            .iter()
            .map(|copy| format!("DROP DATABASE IF EXISTS {};", quoted(copy)))
            .collect();
        self.on_server(&["-e", &drops], b"")
    }

    fn on_server(&self, options: &[&str], input: &[u8]) -> Result<()> {
        self.server.run(&self.server, "", options, input).map(drop)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let copies = self.copies.lock().unwrap();
        let copies: Vec<_> = copies.iter().map(String::as_str).collect();
        if let Err(error) = self.delete(&copies) {
            eprintln!("couldn't delete the copies of {}: {error:#}", self.name);
        }
    }
}

/// With `loose`, the tools of MariaDB don't stop at an option that only the ones of MySQL have.
const DUMP: [&str; 7] = [
    "--default-character-set=utf8mb4",
    "--single-transaction",
    "--routines",
    "--no-tablespaces",
    "--skip-comments",
    "--loose-set-gtid-purged=OFF",
    "--loose-column-statistics=0",
];

/// Takes out what leads back to the original: its name, and the logins that made its triggers, views
/// and procedures, since the server of the copies can have other ones.
fn without_original(data: &[u8], name: &str) -> Vec<u8> {
    let name = regex::escape(&quoted(name));
    let original = format!(r"DEFINER=`[^`\n]*`@`[^`\n]*`|{name}\.");
    let original = bytes::Regex::new(&original).unwrap();
    let mut copy = Vec::with_capacity(data.len());
    for line in data.split_inclusive(|byte| *byte == b'\n') {
        // The rows, which can have any text in them.
        if line.starts_with(b"INSERT ") {
            copy.extend(line);
        } else if !line.starts_with(b"ALTER DATABASE ") {
            copy.extend(&*original.replace_all(line, &b""[..]));
        }
    }
    copy
}

impl Address {
    fn parse(url: &str) -> Result<Self> {
        static URL: LazyLock<Regex> = LazyLock::new(|| {
            let url = r"^(?:mysql|mariadb)://(?:([^:@/]*)(?::([^@/]*))?@)?([^:/?]+)(?::(\d+))?(?:/([^?]*))?(?:\?.*)?$";
            Regex::new(url).unwrap()
        });
        let parts = URL
            .captures(url)
            .context("it needs to look like mysql://user:password@localhost:3306/name")?;
        let part = |index| parts.get(index).map_or("", |part| part.as_str());
        let decoded = |index| percent_decode_str(part(index)).decode_utf8_lossy().into();
        Ok(Self {
            user: decoded(1),
            password: decoded(2),
            host: part(3).into(),
            port: match part(4) {
                "" => 3306,
                port => port.parse()?,
            },
            database: decoded(5),
        })
    }

    /// Runs the client, or with `dump` the tool that writes a database down. It comes from the
    /// container of the server `near` if it has one.
    fn run(&self, near: &Self, tool: &str, options: &[&str], input: &[u8]) -> Result<Vec<u8>> {
        let container = container(near.port);
        // The images of MariaDB don't have the names of MySQL anymore.
        for name in [format!("mysql{tool}"), format!("mariadb-{tool}")] {
            let name = name.trim_end_matches('-');
            let mut command = match &container {
                Some(id) => {
                    let mut docker = Command::new("docker");
                    docker.args(["exec", "-i", "-e", "MYSQL_PWD", id, name]);
                    docker
                }
                None => Command::new(name),
            };
            // Inside its own container a server has another port.
            let port = match container.is_some() && is_local(&self.host) {
                true => 3306,
                false => self.port,
            };
            let host = match is_local(&self.host) {
                true => "127.0.0.1",
                false => &self.host,
            };
            command
                .env("MYSQL_PWD", &self.password)
                .args(["-h", host, "-P", &port.to_string(), "-u", &self.user])
                .args(options)
                .args(Some(&self.database).filter(|name| !name.is_empty()));
            match output(command, input) {
                Ok(output) if output.status.success() => return Ok(output.stdout),
                // Docker's own number for a program that isn't there.
                Ok(output) if output.status.code() == Some(127) => {}
                Ok(output) => bail!("{name} failed: {}", reason(&output.stderr)),
                Err(_) => {}
            }
        }
        bail!(
            "can't run mysql{tool}. The tools of MySQL or MariaDB have to be on your PATH if the server \
             doesn't run in Docker"
        )
    }
}

fn output(mut command: Command, input: &[u8]) -> std::io::Result<Output> {
    let command = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    thread::scope(|scope| {
        // It stops reading after an error, and that one gets reported.
        scope.spawn(move || stdin.write_all(input));
        child.wait_with_output()
    })
}

fn quoted(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves_the_original_out_of_a_copy() {
        let view = "/*!50013 DEFINER=`app`@`%` SQL SECURITY DEFINER */\n/*!50001 VIEW `a` AS select `shop`.`b`.`id` from `b` */;\n";
        let rows = "INSERT INTO `b` VALUES (1,'DEFINER=`app`@`%`, `shop`.`b`');\n";
        let data = format!("ALTER DATABASE `shop` CHARACTER SET latin1 ;\n{view}{rows}");
        let copy = String::from_utf8(without_original(data.as_bytes(), "shop")).unwrap();
        let view = "/*!50013  SQL SECURITY DEFINER */\n/*!50001 VIEW `a` AS select `b`.`id` from `b` */;\n";
        assert_eq!(copy, format!("{view}{rows}"));
    }
}
