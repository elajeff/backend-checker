use std::collections::HashSet;
use std::path::Path;
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Result, bail};

use crate::app::RunningApp;
use crate::checkout;
use crate::database::Source;
use crate::edits::{Followed, Lines};
use crate::follow::Follower;
use crate::progress;
use crate::proxy::{Moment, Proxy, Transaction};
use crate::requests::{Answer, Session};
use crate::settings::{Database, Request, Settings};
use crate::sqlite::Copy;

/// Some apps still send statements after they've answered. They belong to that request, so the next
/// one waits until nothing was sent for this long.
const QUIET: Duration = Duration::from_millis(20);
/// The same after a request that isn't a GET, since an app that has more to do after the answer, such
/// as sending an email, mostly does it after one of those.
const QUIET_AFTER_WRITE: Duration = Duration::from_millis(50);
/// How long it waits at most, since some apps send something all the time.
const AFTER_ANSWER: Duration = Duration::from_millis(100);
/// On a busy computer a statement can come later than that. A check would need a minute more if it
/// waited this long after every request, so it only does for the last one and where two runs differ.
const LONG_WAIT: Duration = Duration::from_millis(500);
/// Where to stop, since an edit that makes one request hang often does it to all of them.
pub const MOST_UNANSWERED: usize = 3;

/// What one version did with the requests.
#[derive(Clone, Default)]
pub struct Run {
    /// Fewer than there are requests if it hung too often.
    pub answers: Vec<Answer>,
    /// How long each answer took.
    pub times: Vec<Duration>,
    pub transactions: Vec<Transaction>,
    pub openapi: Option<String>,
    pub followed: Followed,
    /// When the first request was sent, in seconds since 1970.
    pub started: f64,
    /// How long the requests took.
    pub seconds: f64,
}

/// A version of the backend that's running, with its own copy of the database.
pub struct Version<'a> {
    settings: &'a Settings,
    name: &'a str,
    // Dropped in this order, since the app is connected to the proxy.
    app: RunningApp,
    proxy: Option<Proxy>,
    follower: Follower,
    _copy: Option<Copy>,
    pub session: Session,
    /// Requests to wait longer after.
    pub long_waits: HashSet<usize>,
    /// When it was done with the last request.
    idle_since: Instant,
    run: Run,
}

impl<'a> Version<'a> {
    /// `name` keeps the versions apart that run at the same time. `edited` are the lines to follow.
    pub fn start(
        settings: &'a Settings,
        database: Option<&Source>,
        folder: &Path,
        name: &'a str,
        edited: &Lines,
    ) -> Result<Self> {
        progress::show(name, "starting");
        let (mut proxy, mut copy) = (None, None);
        let places = match database {
            Some(Source::Postgres(server)) => {
                let name = server.copy(name)?;
                let port = proxy.insert(Proxy::start(server.port())?).port;
                vec![("{db_port}", port.to_string()), ("{db_name}", name)]
            }
            Some(Source::Sqlite(file)) => {
                proxy = Some(Proxy::for_sqlite()?);
                let path = &copy.insert(file.copy(name, folder)?).path;
                // Backslashes would be escapes in some of the texts this goes into.
                vec![("{db_file}", path.display().to_string().replace('\\', "/"))]
            }
            None => Vec::new(),
        };
        let database = copy.as_ref().zip(proxy.as_ref());
        let database = database.map(|(copy, proxy)| (copy, proxy.port));
        let follower = Follower::start(&settings.app, folder, name, edited, database)?;
        let app = RunningApp::start(&settings.app, folder, &places, &follower.env);
        let is_sent_to_copy = settings.app.uses("{db_file}") || follower.noted("copy");
        if copy.is_some() && !is_sent_to_copy {
            bail!(
                "nothing tells the app to open the copy of its database file, so the requests would \
                 change the original. Let it read the path from a variable, and set that in \
                 [app.env], such as `DATABASE_URL = \"file:{{db_file}}\"`. If the app doesn't use \
                 that file, remove [database]"
            );
        }
        let app = app?;
        let mut session = Session::new(
            app.url.clone(),
            settings.users.clone(),
            settings.app.answer_seconds,
        );
        session.folders = checkout::own_folders(folder)?;
        if let Some(proxy) = &proxy {
            // The app was asked this during startup too, and that isn't background work.
            proxy.set_moment(Moment::ReadyCheck);
            session.get(settings.app.ready_path())?;
            sleep(AFTER_ANSWER);
            proxy.set_moment(Moment::Idle);
        }
        Ok(Self {
            settings,
            name,
            app,
            proxy,
            follower,
            _copy: copy,
            session,
            long_waits: HashSet::new(),
            idle_since: Instant::now(),
            run: Run::default(),
        })
    }

    /// Starts it and sends the requests. The app goes on running after that.
    pub fn run(
        settings: &'a Settings,
        database: Option<&Source>,
        folder: &Path,
        name: &'a str,
        edited: &Lines,
    ) -> Result<Self> {
        let mut version = Self::start(settings, database, folder, name, edited)?;
        version.send_requests()?;
        Ok(version)
    }

    pub fn url(&self) -> &str {
        &self.app.url
    }

    /// Waits before the first request, to see which statements it sends without being asked.
    pub fn watch(&self) {
        if self.proxy.is_some() {
            sleep(Duration::from_secs(self.settings.idle_seconds));
        }
    }

    /// How long ago it was done with the last request.
    pub fn idle(&self) -> Duration {
        self.idle_since.elapsed()
    }

    /// What it did until now.
    pub fn so_far(&mut self) -> &Run {
        if let Some(proxy) = &self.proxy {
            self.run.transactions.extend(proxy.take_transactions());
        }
        &self.run
    }

    /// Stops early if it hangs too often.
    pub fn send_requests(&mut self) -> Result<()> {
        let openapi = self.settings.app.openapi.as_ref();
        self.run.openapi = openapi.map(|path| self.session.get(path)).transpose()?;
        let started = SystemTime::now().duration_since(UNIX_EPOCH)?;
        let total = self.settings.sent().count();
        for (index, request) in self.settings.sent().enumerate() {
            progress::show(self.name, &format!("request {} of {total}", index + 1));
            if let Some(proxy) = &self.proxy {
                proxy.set_moment(Moment::Request(index));
            }
            let sent = Instant::now();
            self.run.answers.push(self.session.send(request)?);
            self.run.times.push(sent.elapsed());
            match self.long_waits.contains(&index) {
                true => sleep(LONG_WAIT),
                false => self.wait_until_quiet(request),
            }
            if self.session.unanswered == MOST_UNANSWERED {
                break;
            }
        }
        // Java also tells from another thread which lines ran, so that comes later too.
        sleep(LONG_WAIT);
        self.idle_since = Instant::now();
        if let Some(proxy) = &self.proxy {
            proxy.set_moment(Moment::After(self.idle_since));
        }
        progress::show(self.name, "done");
        let ended = SystemTime::now().duration_since(UNIX_EPOCH)?;
        self.run.started = started.as_secs_f64();
        self.run.seconds = (ended - started).as_secs_f64();
        Ok(())
    }

    fn wait_until_quiet(&self, request: &Request) {
        let Some(proxy) = &self.proxy else { return };
        let quiet = match request.send.starts_with("GET ") {
            true => QUIET,
            false => QUIET_AFTER_WRITE,
        };
        let answered = Instant::now();
        while answered.elapsed() < AFTER_ANSWER {
            let last = proxy.last_message().unwrap_or(answered).max(answered);
            if last.elapsed() >= quiet {
                break;
            }
            sleep(Duration::from_millis(1));
        }
    }

    pub fn stop(self) -> Result<Run> {
        let mut run = self.run;
        drop(self.app);
        let is_sqlite = matches!(self.settings.database, Some(Database::File(_)));
        if is_sqlite && !self.settings.app.uses("{db_file}") && !self.follower.noted("opened") {
            bail!("the app never opened its copy of the database");
        }
        run.followed = self.follower.finish();
        if let Some(proxy) = self.proxy {
            let rest = proxy.finish();
            if rest.is_none() && !is_sqlite {
                bail!("the app never connected to its copy of the database");
            }
            run.transactions.extend(rest.into_iter().flatten());
        }
        Ok(run)
    }
}
