use std::hash::{DefaultHasher, Hash, Hasher};
use std::net::Ipv4Addr;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use postgres::config::Host;
use postgres::{Client, Config, NoTls};

/// What each version gets a copy of. The project's own database is only read.
pub struct Source {
    server: Config,
    name: String,
    port: u16,
    /// Different in each project folder, since only checks in the same folder wait for each other.
    id: u64,
    /// Postgres can't copy a database that something is connected to, such as the dev server. Then
    /// this is a copy made with `pg_dump`, and the versions get copies of it.
    dumped: Option<DatabaseCopy>,
}

impl Source {
    pub fn open(url: &str, project: &Path) -> Result<Self> {
        let config: Config = url.parse().context("can't use the database url")?;
        let name = config
            .get_dbname()
            .context("the database url has no database name")?;
        let local = |host: &Host| match host {
            Host::Tcp(name) => ["localhost", "127.0.0.1", "::1"].contains(&name.as_str()),
            #[cfg(unix)]
            Host::Unix(_) => false,
        };
        if !config.get_hosts().iter().all(local) {
            bail!(
                "the database has to run on this machine, so a shared one can't be hit by accident"
            );
        }

        let mut id = DefaultHasher::new();
        project.hash(&mut id);
        let mut server = config.clone();
        server.dbname("postgres");
        // For `localhost` it would try IPv6 first, and on Windows that takes two seconds if the
        // server only listens on IPv4, as one in Docker often does.
        server.hostaddr(Ipv4Addr::LOCALHOST.into());
        let mut source = Self {
            server,
            name: name.into(),
            port: config.get_ports().first().copied().unwrap_or(5432),
            id: id.finish(),
            dumped: None,
        };
        let connections = "SELECT count(*) FROM pg_stat_activity WHERE datname = $1 AND backend_type = 'client backend'";
        let connections: i64 = connect(&source.server)?
            .query_one(connections, &[&source.name])?
            .get(0);
        if connections > 0 {
            let copy = source.create("data", "template0")?;
            source
                .dump_into(&copy.name)
                .with_context(|| format!("can't copy {name} while something is connected to it"))?;
            source.dumped = Some(copy);
        }
        Ok(source)
    }

    pub fn copy(&self, version: &str) -> Result<DatabaseCopy> {
        let template = self.dumped.as_ref().map_or(&self.name, |copy| &copy.name);
        self.create(version, template)
            .with_context(|| format!("can't copy {template}"))
    }

    fn create(&self, version: &str, template: &str) -> Result<DatabaseCopy> {
        // Postgres cuts names off at 63 bytes, and then the versions would share a copy.
        let name = &self.name[..self.name.floor_char_boundary(20)];
        let copy = DatabaseCopy {
            server: self.server.clone(),
            name: format!("{name}_backend_checker_{version}_{:x}", self.id),
            port: self.port,
        };
        // An interrupted run leaves its copy behind.
        copy.delete()?;
        connect(&self.server)?.batch_execute(&format!(
            "CREATE DATABASE {} TEMPLATE {}",
            quoted(&copy.name),
            quoted(template)
        ))?;
        Ok(copy)
    }

    fn dump_into(&self, copy: &str) -> Result<()> {
        // `pg_dump` can't be older than the server, and the one next to the server never is.
        let port = self.port.to_string();
        let filter = format!("publish={port}");
        let containers = Command::new("docker")
            .args(["ps", "--filter", &filter, "--format", "{{.ID}}"])
            .output();
        let containers = containers.map(|output| String::from_utf8_lossy(&output.stdout).into());
        let containers: String = containers.unwrap_or_default();
        let password = self.server.get_password().unwrap_or_default();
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
            command.args(["-U", self.server.get_user().unwrap_or("postgres")]);
            command.env("PGPASSWORD", &*password);
            command
        };

        let mut dump = program("pg_dump")
            .arg(&self.name)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("can't run pg_dump")?;
        let restore = program("psql")
            .args(["-X", "-q", "-v", "ON_ERROR_STOP=1", copy])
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
}

/// A copy of the project's database for one version. Dropping it deletes the copy.
pub struct DatabaseCopy {
    server: Config,
    pub name: String,
    pub port: u16,
}

impl DatabaseCopy {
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
    let port = server.get_ports().first().unwrap_or(&5432);
    let client = server.connect(NoTls);
    client.with_context(|| format!("can't connect to PostgreSQL on port {port}"))
}

fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}
