use std::hash::{DefaultHasher, Hash, Hasher};
use std::net::Ipv4Addr;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::thread;

use anyhow::{Context, Result, bail};
use postgres::config::{Host, SslMode};
use postgres::{Client, Config, NoTls};

use crate::{mysql, sqlite};

/// Where the copies for the versions come from.
pub enum Source {
    Postgres(Box<Server>),
    Mysql(mysql::Server),
    Sqlite(sqlite::File),
}

/// A copy of the project's database, which itself is only read. Every version gets a copy of this
/// one, so they start with the same data, whatever a dev server does to the original meanwhile.
pub struct Server {
    server: Config,
    /// Of the original.
    pub name: String,
    /// Different in each project folder, since only checks in the same folder wait for each other.
    id: u64,
    /// The name of that copy.
    data: String,
    /// That one and those of the versions. They stay until the end, since Postgres saves every other
    /// database to disk before it deletes one, and that holds up versions that are still running.
    copies: Mutex<Vec<DatabaseCopy>>,
}

impl Server {
    /// The copies are made on the server of `copy_to`, or next to the original.
    pub fn open(url: &str, copy_to: Option<&str>, project: &Path) -> Result<Self> {
        let original: Config = url.parse().context("can't use the database url")?;
        let name = original
            .get_dbname()
            .context("the database url has no database name")?
            .to_string();
        let mut server: Config = match copy_to {
            Some(url) => url.parse().context("can't use copy_to")?,
            None => original.clone(),
        };
        if !is_on_this_machine(&server) {
            bail!(
                "\
the database runs on another machine, and the copies need a PostgreSQL on this one. Add its address \
to [database], such as `copy_to = \"postgresql://postgres:postgres@localhost:5432\"`. The original \
is only read"
            );
        }
        server.dbname("postgres");
        // For `localhost` it would try IPv6 first, and on Windows that takes two seconds if the
        // server only listens on IPv4, as one in Docker often does.
        server.hostaddr(Ipv4Addr::LOCALHOST.into());

        let id = id_of(project);
        let copy = |template| DatabaseCopy::create(&server, copy_name(&name, "data", id), template);
        let data = if copy_to.is_some() {
            dump_to_other_server(&original, &name, &server, || copy("template0"))
                .with_context(|| format!("can't copy {name}"))?
        } else if is_unused(&server, &name)? {
            copy(&name).with_context(|| format!("can't copy {name}"))?
        } else {
            // Postgres can't use it as a template while something is connected to it.
            let copy = copy("template0")?;
            dump(&server, &name, &server, &copy.name, &[])
                .with_context(|| format!("can't copy {name} while something is connected to it"))?;
            copy
        };
        Ok(Self {
            server,
            name,
            id,
            data: data.name.clone(),
            copies: Mutex::new(vec![data]),
        })
    }

    /// Makes a copy for one version and returns its name. If the version ran before, that copy goes.
    pub fn copy(&self, version: &str) -> Result<String> {
        let name = copy_name(&self.name, version, self.id);
        self.copies.lock().unwrap().retain(|copy| copy.name != name);
        let copy = DatabaseCopy::create(&self.server, name.clone(), &self.data)?;
        self.copies.lock().unwrap().push(copy);
        Ok(name)
    }

    pub fn port(&self) -> u16 {
        port(&self.server)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let copies = self.copies.get_mut().unwrap();
        // All at once, or Postgres would save the ones to disk that are deleted next.
        thread::scope(|scope| {
            for copy in copies.drain(..) {
                scope.spawn(|| drop(copy));
            }
        });
    }
}

pub fn id_of(project: &Path) -> u64 {
    let mut id = DefaultHasher::new();
    project.hash(&mut id);
    id.finish()
}

/// Postgres cuts names off at 63 bytes, and then the versions would share a copy.
pub fn copy_name(name: &str, version: &str, id: u64) -> String {
    let name = &name[..name.floor_char_boundary(20)];
    format!("{name}_backend_checker_{version}_{id:x}")
}

pub fn is_local(host: &str) -> bool {
    ["localhost", "127.0.0.1", "::1"].contains(&host)
}

fn is_on_this_machine(server: &Config) -> bool {
    server.get_hosts().iter().all(|host| match host {
        Host::Tcp(name) => is_local(name),
        #[cfg(unix)]
        Host::Unix(_) => false,
    })
}

fn is_unused(server: &Config, name: &str) -> Result<bool> {
    let connections = "SELECT count(*) FROM pg_stat_activity WHERE datname = $1 AND backend_type = 'client backend'";
    let connections: i64 = connect(server)?.query_one(connections, &[&name])?.get(0);
    Ok(connections == 0)
}

/// The owners and their rights only exist on the other server if it has the same logins, as two
/// from Supabase do. Without them everything belongs to the login of the copy.
fn dump_to_other_server(
    original: &Config,
    name: &str,
    server: &Config,
    create: impl Fn() -> Result<DatabaseCopy>,
) -> Result<DatabaseCopy> {
    let copy = create()?;
    if dump(original, name, server, &copy.name, &[]).is_ok() {
        return Ok(copy);
    }
    // The next one has the same name.
    drop(copy);
    let copy = create()?;
    let without_owners = ["--no-owner", "--no-privileges"];
    dump(original, name, server, &copy.name, &without_owners)?;
    Ok(copy)
}

/// Copies the tables and rows of the database `name` into the empty one `into`.
fn dump(
    original: &Config,
    name: &str,
    server: &Config,
    into: &str,
    options: &[&str],
) -> Result<()> {
    // `pg_dump` can't be older than the server, and the one next to the server never is.
    let near = if is_on_this_machine(original) {
        original
    } else {
        server
    };
    let mut dump = program("pg_dump", near, original)
        .args(options)
        .arg(name)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("can't run pg_dump")?;
    let restore = program("psql", server, server)
        .args(["-X", "-q", "-v", "ON_ERROR_STOP=1", into])
        .stdin(dump.stdout.take().unwrap())
        .output()
        .context("can't run psql")?;
    let dump = dump.wait_with_output()?;
    // If one stops, the other one only says that the connection is gone.
    for (name, output) in [("psql", restore), ("pg_dump", dump)] {
        if !output.status.success() {
            bail!("{name} failed: {}", reason(&output.stderr));
        }
    }
    Ok(())
}

/// The line of a tool's output that says what went wrong.
pub fn reason(output: &[u8]) -> String {
    let text = String::from_utf8_lossy(output);
    let mut lines = text.lines();
    let reason = lines.find(|line| line.to_lowercase().contains("error"));
    reason.unwrap_or("it gave no reason").into()
}

/// The Docker container that has this port on this machine.
pub fn container(port: u16) -> Option<String> {
    let filter = format!("publish={port}");
    let containers = Command::new("docker")
        .args(["ps", "--filter", &filter, "--format", "{{.ID}}"])
        .output();
    let containers = String::from_utf8_lossy(&containers.ok()?.stdout).into_owned();
    containers.lines().next().map(String::from)
}

/// Runs in the container of the server `near` if it has one, and connects to `server`.
fn program(name: &str, near: &Config, server: &Config) -> Command {
    let container = container(port(near));
    let mut command = match &container {
        Some(id) => {
            let mut docker = Command::new("docker");
            docker.args([
                "exec",
                "-i",
                "-e",
                "PGPASSWORD",
                "-e",
                "PGSSLMODE",
                id,
                name,
            ]);
            docker
        }
        None => Command::new(name),
    };
    let host = match server.get_hosts().first() {
        Some(Host::Tcp(name)) if !is_local(name) => name,
        _ => "127.0.0.1",
    };
    // Inside its own container a server has another port.
    if container.is_none() || !is_on_this_machine(server) {
        command.args(["-h", host, "-p", &port(server).to_string()]);
    }
    command.args(["-U", server.get_user().unwrap_or("postgres")]);
    let password = server.get_password().unwrap_or_default();
    command.env("PGPASSWORD", &*String::from_utf8_lossy(password));
    let mode = match server.get_ssl_mode() {
        SslMode::Require => "require",
        SslMode::Disable => "disable",
        _ => "prefer",
    };
    command.env("PGSSLMODE", mode);
    command
}

/// A copy of the project's database. Dropping it deletes the copy.
struct DatabaseCopy {
    server: Config,
    name: String,
}

impl DatabaseCopy {
    fn create(server: &Config, name: String, template: &str) -> Result<Self> {
        let copy = Self {
            server: server.clone(),
            name,
        };
        // An interrupted run leaves its copy behind.
        copy.delete()?;
        let name = quoted(&copy.name);
        let mut client = connect(server)?;
        // Since version 15 every page of a copy is also written to the log, unless this is set. For a
        // small one that's faster, since Postgres doesn't have to save everything to disk first.
        let is_large = "SELECT current_setting('server_version_num')::int >= 150000 \
                        AND pg_database_size($1::text::name) > 200000000";
        let strategy = match client.query_one(is_large, &[&template])?.get(0) {
            true => "STRATEGY FILE_COPY",
            false => "",
        };
        client.batch_execute(&format!(
            "CREATE DATABASE {name} TEMPLATE {} {strategy}",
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
