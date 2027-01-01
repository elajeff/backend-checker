use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use percent_encoding::percent_decode_str;
use ureq::http::Uri;

use crate::log::{Log, Transaction};
use crate::monitor::Monitor;
use crate::proxy::Proxy;

/// Says which version a database belongs to, so one that a killed check left behind is used again.
pub const OWNER: &str = "backend-checker";

/// Most servers have 16.
const MOST_DATABASES: usize = 64;

/// Empties a database and puts the mark back in one step. Without it, another version would take the
/// database as an empty one.
const FLUSH: &str = "local done = redis.call('FLUSHDB', unpack(ARGV, 2)) \
                     redis.call('SET', KEYS[1], ARGV[1]) return done";

/// How long the server can take to answer the check itself.
const LONGEST: Duration = Duration::from_secs(5);

/// The project's Redis for one version. Redis has numbered databases, and a proxy sends the version
/// to ones that were empty. If two versions shared one, the second would read the answers that the
/// first one cached.
pub struct Redis {
    proxy: Proxy,
    databases: Arc<Databases>,
    /// Where Redis tells what it runs.
    monitor: TcpStream,
    /// For what the check itself sends.
    server: Connection,
    /// Gets something each time `monitor` has come to an `ECHO` of the check.
    caught_up: Receiver<()>,
}

struct Databases {
    port: u16,
    /// What signs in to the server, if it needs that.
    login: Option<Vec<String>>,
    owner: String,
    /// The number the app asks for, and the one it gets.
    used: Mutex<Vec<(String, usize)>>,
}

impl Redis {
    /// `name` keeps the versions apart that run at the same time. What the app writes goes into `log`.
    pub fn start(url: &str, folder: &Path, name: &str, log: &Log) -> Result<Self> {
        let (port, login) = parse(url)?;
        let mut owner = DefaultHasher::new();
        (folder, name).hash(&mut owner);
        let databases = Arc::new(Databases {
            port,
            login,
            owner: format!("{:x}", owner.finish()),
            used: Mutex::default(),
        });
        let mut monitor = databases.connect()?;
        monitor
            .ask(&["MONITOR"])
            .context("can't see what the app writes to Redis")?;
        monitor.0.get_ref().set_read_timeout(None)?;
        let (watched, log) = (Arc::clone(&databases), log.clone());
        let connection = monitor.0.get_ref().try_clone()?;
        let (has_caught_up, caught_up) = channel();
        thread::spawn(move || watch(monitor.0, &watched, &log, &has_caught_up));
        let server = databases.connect()?;
        // Not only when the app connects, so that a problem with the server is reported.
        databases.number("0")?;
        let shared = Arc::clone(&databases);
        let proxy = Proxy::listen(move |client| pass_on(&client, &shared))?;
        Ok(Self {
            proxy,
            databases,
            monitor: connection,
            server,
            caught_up,
        })
    }

    pub fn port(&self) -> u16 {
        self.proxy.port
    }

    /// Waits until everything that Redis has run is in the log. On a busy computer that can take
    /// longer than the app's answer.
    pub fn catch_up(&mut self) -> Result<()> {
        self.server.ask(&["ECHO", &self.databases.owner])?;
        let waited = self.caught_up.recv_timeout(LONGEST);
        waited.context("Redis stopped telling what the app writes")
    }

    /// Empties the databases again. The app has to be stopped first. Returns whether it ever
    /// connected.
    pub fn finish(mut self) -> Result<bool> {
        let was_used = self.proxy.finish();
        let _ = self.monitor.shutdown(Shutdown::Both);
        let server = &mut self.server;
        for (_, number) in &*self.databases.used.lock().unwrap() {
            server.ask(&["SELECT", &number.to_string()])?;
            server.ask(&["FLUSHDB"])?;
        }
        Ok(was_used)
    }
}

fn parse(url: &str) -> Result<(u16, Option<Vec<String>>)> {
    let uri: Uri = url.parse().context("can't use the redis url")?;
    if uri.scheme_str() != Some("redis") {
        bail!("the redis url has to start with redis://");
    }
    if !matches!(uri.host(), Some("localhost" | "127.0.0.1" | "[::1]")) {
        bail!(
            "\
the Redis in [redis] runs on another machine. Use one on this machine, such as \
`redis://localhost:6379`. The versions start with an empty one, so it needs no data"
        );
    }
    let authority = uri.authority().map_or("", |authority| authority.as_str());
    let login = authority.rsplit_once('@').map(|(login, _)| {
        let (user, password) = login.split_once(':').unwrap_or(("", login));
        let parts = ["AUTH", user, password].into_iter();
        parts
            .filter(|part| !part.is_empty())
            .map(|part| percent_decode_str(part).decode_utf8_lossy().into())
            .collect()
    });
    Ok((uri.port_u16().unwrap_or(6379), login))
}

impl Databases {
    fn connect(&self) -> Result<Connection> {
        let server = TcpStream::connect(("127.0.0.1", self.port))
            .with_context(|| format!("can't connect to Redis on port {}", self.port))?;
        server.set_nodelay(true)?;
        server.set_read_timeout(Some(LONGEST))?;
        let mut connection = Connection(BufReader::new(server));
        if let Some(login) = &self.login {
            let login: Vec<_> = login.iter().map(String::as_str).collect();
            connection.ask(&login).context("can't sign in to Redis")?;
        }
        Ok(connection)
    }

    /// The database to use when the app asks for `wanted`.
    fn number(&self, wanted: &str) -> Result<usize> {
        let mut used = self.used.lock().unwrap();
        if let Some((_, number)) = used.iter().find(|(name, _)| name == wanted) {
            return Ok(*number);
        }
        let mut server = self.connect()?;
        server.ask(&["PING"])?;
        let last = (1..MOST_DATABASES)
            .take_while(|number| server.ask(&["SELECT", &number.to_string()]).is_ok())
            .last()
            .unwrap_or_default();
        // The project itself mostly uses the first ones, and they can be empty right now.
        for number in (1..=last).rev() {
            if used.iter().any(|(_, other)| *other == number) {
                continue;
            }
            server.ask(&["SELECT", &number.to_string()])?;
            if server.ask(&["GET", OWNER])?.as_ref() == Some(&self.owner) {
                server.ask(&["FLUSHDB"])?;
            } else if server.ask(&["DBSIZE"])?.as_deref() != Some("0") {
                continue;
            }
            // Another check could have found it empty too.
            if server.ask(&["SET", OWNER, &self.owner, "NX"])?.is_some() {
                used.push((wanted.into(), number));
                return Ok(number);
            }
        }
        bail!(
            "Redis on port {} has no empty database left for a version. A check needs three, and \
             `databases` in redis.conf says how many there are",
            self.port
        );
    }
}

/// For the few commands that a check sends itself.
struct Connection(BufReader<TcpStream>);

impl Connection {
    /// None if there's no such value.
    fn ask(&mut self, command: &[&str]) -> Result<Option<String>> {
        let command: Vec<_> = command
            .iter()
            .map(|part| part.as_bytes().to_vec())
            .collect();
        self.0.get_mut().write_all(&encode(&command))?;
        let mut line = String::new();
        self.0.read_line(&mut line)?;
        let (kind, text) = line.trim_end().split_at_checked(1).context("no answer")?;
        match kind {
            "-" => bail!("Redis says: {text}"),
            "$" if text != "-1" => {
                let mut value = vec![0; text.parse::<usize>()? + 2];
                self.0.read_exact(&mut value)?;
                value.truncate(value.len() - 2);
                Ok(Some(String::from_utf8_lossy(&value).into()))
            }
            "$" | "_" => Ok(None),
            _ => Ok(Some(text.into())),
        }
    }
}

/// Every server lists the commands for all its databases.
fn watch(
    mut lines: BufReader<TcpStream>,
    databases: &Databases,
    log: &Log,
    has_caught_up: &Sender<()>,
) {
    let mut monitor = Monitor::new(&databases.owner);
    let echo = format!("\"ECHO\" \"{}\"", databases.owner);
    let mut line = String::new();
    while lines.read_line(&mut line).is_ok_and(|length| length > 0) {
        let is_own = |number| {
            let used = databases.used.lock().unwrap();
            used.iter().any(|(_, own)| *own == number)
        };
        let written = monitor.statements(&line, is_own);
        if !written.is_empty() {
            let moment = log.sent();
            log.add(written.into_iter().map(|done| Transaction {
                moment,
                statements: vec![done],
            }));
        }
        if line.contains(&echo) {
            let _ = has_caught_up.send(());
        }
        line.clear();
    }
}

fn pass_on(client: &TcpStream, databases: &Databases) -> io::Result<()> {
    let connect = || -> Result<_> {
        let mut server = databases.connect()?;
        server.ask(&["SELECT", &databases.number("0")?.to_string()])?;
        let server = server.0.into_inner();
        // The app can wait for a message as long as it wants.
        server.set_read_timeout(None)?;
        Ok(server)
    };
    let server = connect().map_err(io::Error::other)?;
    client.set_nodelay(true)?;
    thread::scope(|scope| {
        scope.spawn(|| {
            let _ = io::copy(&mut &server, &mut &*client);
            let _ = client.shutdown(Shutdown::Both);
        });
        let _ = pass_commands(client, &server, databases);
        let _ = server.shutdown(Shutdown::Both);
    });
    Ok(())
}

fn pass_commands(client: &TcpStream, server: &TcpStream, databases: &Databases) -> io::Result<()> {
    let mut client = BufReader::new(client);
    let mut server = BufWriter::new(server);
    while let Some(mut command) = read_command(&mut client)? {
        match &mut command[..] {
            [name, number] if name.eq_ignore_ascii_case(b"SELECT") => {
                let wanted = String::from_utf8_lossy(number).into_owned();
                let mapped = databases.number(&wanted).map_err(io::Error::other)?;
                *number = mapped.to_string().into();
            }
            // `FLUSHALL` would empty the project's own databases too.
            [name, options @ ..]
                if name.eq_ignore_ascii_case(b"FLUSHALL")
                    || name.eq_ignore_ascii_case(b"FLUSHDB") =>
            {
                let flush = ["EVAL", FLUSH, "1", OWNER, &databases.owner];
                let flush = flush.map(|part| part.as_bytes().to_vec());
                command = [&flush[..], options].concat();
            }
            _ => {}
        }
        server.write_all(&encode(&command))?;
        if client.buffer().is_empty() {
            server.flush()?;
        }
    }
    Ok(())
}

/// The name of a command and what comes after it. None at the end of the connection.
fn read_command(client: &mut impl BufRead) -> io::Result<Option<Vec<Vec<u8>>>> {
    let mut line = String::new();
    if client.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    let number = |text: &str| text.trim_end().parse::<usize>().map_err(io::Error::other);
    let Some(count) = line.strip_prefix('*') else {
        // Typed by hand, or by a small script.
        let words = line.split_whitespace();
        return Ok(Some(words.map(|word| word.into()).collect()));
    };
    let mut parts = Vec::new();
    for _ in 0..number(count)? {
        line.clear();
        client.read_line(&mut line)?;
        let mut part = vec![0; number(line.trim_start_matches('$'))? + 2];
        client.read_exact(&mut part)?;
        part.truncate(part.len() - 2);
        parts.push(part);
    }
    Ok(Some(parts))
}

fn encode(command: &[Vec<u8>]) -> Vec<u8> {
    let mut text = format!("*{}\r\n", command.len()).into_bytes();
    for part in command {
        text.extend(format!("${}\r\n", part.len()).bytes());
        text.extend(part);
        text.extend(b"\r\n");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "needs TEST_REDIS_URL"]
    fn keeps_its_database_when_the_app_empties_it() {
        let url = std::env::var("TEST_REDIS_URL").expect("TEST_REDIS_URL is not set");
        let start = |name| Redis::start(&url, Path::new("empties"), name, &Log::default()).unwrap();
        let old = start("old");
        let mut app = TcpStream::connect(("127.0.0.1", old.port())).unwrap();
        app.write_all(&encode(&[b"FLUSHALL".to_vec()])).unwrap();
        let mut answer = [0; 5];
        app.read_exact(&mut answer).unwrap();
        assert_eq!(&answer, b"+OK\r\n");
        let new = start("new");
        let number = |redis: &Redis| redis.databases.used.lock().unwrap()[0].1;
        assert_ne!(number(&old), number(&new));
        drop(app);
        old.finish().unwrap();
        new.finish().unwrap();
    }

    #[test]
    fn reads_the_address() {
        let login = |url| parse(url).unwrap().1.unwrap_or_default().join(" ");
        assert_eq!(parse("redis://localhost").unwrap().0, 6379);
        assert_eq!(parse("redis://127.0.0.1:6380/2").unwrap().0, 6380);
        assert_eq!(login("redis://localhost"), "");
        assert_eq!(login("redis://:a%40b@localhost"), "AUTH a@b");
        assert_eq!(login("redis://ria:secret@localhost"), "AUTH ria secret");
        assert!(parse("redis://cache.example.com:6379").is_err());
    }
}
