use anyhow::{Context, Result, bail};
use postgres::config::Host;
use postgres::{Config, NoTls};

/// A copy of the project's database for one version. Dropping it deletes the copy.
pub struct DatabaseCopy {
    server: Config,
    pub name: String,
    pub port: u16,
}

impl DatabaseCopy {
    pub fn create(url: &str, version: &str) -> Result<Self> {
        let config: Config = url.parse().context("can't use the database url")?;
        let source = config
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

        let mut server = config.clone();
        server.dbname("postgres");
        let copy = Self {
            server,
            name: format!("{source}_backend_checker_{version}"),
            port: config.get_ports().first().copied().unwrap_or(5432),
        };
        // An interrupted run leaves its copy behind.
        copy.delete()?;
        let create = format!(
            "CREATE DATABASE {} TEMPLATE {}",
            quoted(&copy.name),
            quoted(source)
        );
        copy.run(&create).with_context(|| {
            format!("can't copy {source}, which works only while nothing else is connected to it")
        })?;
        Ok(copy)
    }

    fn delete(&self) -> Result<()> {
        self.run(&format!(
            "DROP DATABASE IF EXISTS {} WITH (FORCE)",
            quoted(&self.name)
        ))
    }

    fn run(&self, sql: &str) -> Result<()> {
        let mut client = self
            .server
            .connect(NoTls)
            .context("can't connect to Postgres")?;
        Ok(client.batch_execute(sql)?)
    }
}

impl Drop for DatabaseCopy {
    fn drop(&mut self) {
        if let Err(error) = self.delete() {
            eprintln!("couldn't delete {}: {error:#}", self.name);
        }
    }
}

fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}
