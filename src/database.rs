use std::hash::{DefaultHasher, Hash, Hasher};
use std::net::Ipv4Addr;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use postgres::config::Host;
use postgres::{Client, Config, NoTls};

/// A copy of the project's database, which itself is only read. Every version gets a copy of this
/// one, so they start with the same data, whatever a dev server does to the original meanwhile.
pub struct Source {
    server: Config,
    name: String,
    /// Different in each project folder, since only checks in the same folder wait for each other.
    id: u64,
    data: DatabaseCopy,
}

impl Source {
    pub fn open(url: &str, project: &Path) -> Result<Self> {
        let mut server: Config = url.parse().context("can't use the database url")?;
        let name = server
            .get_dbname()
            .context("the database url has no database name")?
            .to_string();
        let local = |host: &Host| match host {
            Host::Tcp(name) => ["localhost", "127.0.0.1", "::1"].contains(&name.as_str()),
            #[cfg(unix)]
            Host::Unix(_) => false,
        };
        if !server.get_hosts().iter().all(local) {
            bail!(
                "the database has to run on this machine, so a shared one can't be hit by accident"
            );
        }
        server.dbname("postgres");
        // For `localhost` it would try IPv6 first, and on Windows that takes two seconds if the
        // server only listens on IPv4, as one in Docker often does.
        server.hostaddr(Ipv4Addr::LOCALHOST.into());

        let mut id = DefaultHasher::new();
        project.hash(&mut id);
        let id = id.finish();
        let connections = "SELECT count(*) FROM pg_stat_activity WHERE datname = $1 AND backend_type = 'client backend'";
        let connections: i64 = connect(&server)?.query_one(connections, &[&name])?.get(0);
        let copy = |template| DatabaseCopy::create(&server, copy_name(&name, "data", id), template);
        let data = if connections == 0 {
            copy(&name).with_context(|| format!("can't copy {name}"))?
        } else {
            // Postgres can't use it as a template while something is connected to it.
            let copy = copy("template0")?;
            dump(&server, &name, &copy.name)
                .with_context(|| format!("can't copy {name} while something is connected to it"))?;
            copy
        };
        Ok(Self {
            server,
            name,
            id,
            data,
        })
    }

    pub fn copy(&self, version: &str) -> Result<DatabaseCopy> {
        let name = copy_name(&self.name, version, self.id);
        DatabaseCopy::create(&self.server, name, &self.data.name)
    }
}

/// Postgres cuts names off at 63 bytes, and then the versions would share a copy.
fn copy_name(name: &str, version: &str, id: u64) -> String {
    let name = &name[..name.floor_char_boundary(20)];
    format!("{name}_backend_checker_{version}_{id:x}")
}

/// Copies the tables and rows of the database `from` into the empty one `into`.
fn dump(server: &Config, from: &str, into: &str) -> Result<()> {
    // `pg_dump` can't be older than the server, and the one next to the server never is.
    let port = port(server).to_string();
    let filter = format!("publish={port}");
    let containers = Command::new("docker")
        .args(["ps", "--filter", &filter, "--format", "{{.ID}}"])
        .output();
    let containers = containers.map(|output| String::from_utf8_lossy(&output.stdout).into());
    let containers: String = containers.unwrap_or_default();
    let password = server.get_password().unwrap_or_default();
    let password = String::from_utf8_lossy(password);
    let program = |name: &str| {
        let mut command = match containers.lines().next() {
            Some(id) => {
                let mut docker = Command::new("docker");
                docker.args(["exec", "-i", "-e", "PGPASSWORD", id, name]);
                docker
            }
            None => {
                let mut command = Command::new(name);
                command.args(["-h", "127.0.0.1", "-p", &port]);
                command
            }
        };
        command.args(["-U", server.get_user().unwrap_or("postgres")]);
        command.env("PGPASSWORD", &*password);
        command
    };

    let mut dump = program("pg_dump")
        .arg(from)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("can't run pg_dump")?;
    let restore = program("psql")
        .args(["-X", "-q", "-v", "ON_ERROR_STOP=1", into])
        .stdin(dump.stdout.take().unwrap())
        .output()
        .context("can't run psql")?;
    for (name, output) in [("pg_dump", dump.wait_with_output()?), ("psql", restore)] {
        if !output.status.success() {
            let text = String::from_utf8_lossy(&output.stderr);
            bail!("{name} failed: {}", text.trim());
        }
    }
    Ok(())
}

/// A copy of the project's database for one version. Dropping it deletes the copy.
pub struct DatabaseCopy {
    server: Config,
    pub name: String,
    pub port: u16,
}

impl DatabaseCopy {
    fn create(server: &Config, name: String, template: &str) -> Result<Self> {
        let copy = Self {
            server: server.clone(),
            port: port(server),
            name,
        };
        // An interrupted run leaves its copy behind.
        copy.delete()?;
        let name = quoted(&copy.name);
        let mut client = connect(server)?;
        client.batch_execute(&format!(
            "CREATE DATABASE {name} TEMPLATE {}",
            quoted(template)
        ))?;
        // Or every commit waits for the disk, and on a busy one that can take a second. A copy doesn't
        // have to survive a crash.
        client.batch_execute(&format!(
            "ALTER DATABASE {name} SET synchronous_commit = off"
        ))?;
        Ok(copy)
    }

    fn delete(&self) -> Result<()> {
        let drop = format!(
            "DROP DATABASE IF EXISTS {} WITH (FORCE)",
            quoted(&self.name)
        );
        Ok(connect(&self.server)?.batch_execute(&drop)?)
    }
}

impl Drop for DatabaseCopy {
    fn drop(&mut self) {
        if let Err(error) = self.delete() {
            eprintln!("couldn't delete {}: {error:#}", self.name);
        }
    }
}

fn connect(server: &Config) -> Result<Client> {
    let client = server.connect(NoTls);
    client.with_context(|| format!("can't connect to PostgreSQL on port {}", port(server)))
}

fn port(server: &Config) -> u16 {
    server.get_ports().first().copied().unwrap_or(5432)
}

fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}
