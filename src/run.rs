use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow, bail};

use crate::app::RunningApp;
use crate::checkout;
use crate::database::Source;
use crate::edits::{Followed, Lines};
use crate::files;
use crate::follow::Follower;
use crate::log::{self, Log, Moment, Transaction};
use crate::mysql;
use crate::outside::Outside;
use crate::progress;
use crate::proxy::Proxy;
use crate::redis::Redis;
use crate::report;
use crate::requests::{Answer, Session};
use crate::settings::{Request, Settings};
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
/// How long messages can go on after one, since some apps send them all the time.
const LONGEST_MESSAGES: Duration = Duration::from_secs(2);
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
    /// Whether it got a Redis and never connected to it.
    pub ignored_redis: bool,
}

/// A version of the backend that's running, with its own copy of the database.
pub struct Version<'a> {
    settings: &'a Settings,
    name: &'a str,
    // Dropped in this order, since the app is connected to the proxy.
    app: RunningApp,
    proxy: Option<Proxy>,
    redis: Option<Redis>,
    log: Log,
    follower: Follower,
    /// Where the app runs, as it writes that itself.
    folder: PathBuf,
    _copy: Option<Copy>,
    pub session: Session,
    /// To stop after this one.
    pub most_requests: usize,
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
        let log = Log::default();
        let (mut proxy, mut copy) = (None, None);
        let mut places = match database {
            Some(Source::Postgres(server)) => {
                let name = server.copy(name)?;
                let port = proxy.insert(Proxy::start(server.port(), &log)?).port;
                vec![("{db_port}", port.to_string()), ("{db_name}", name)]
            }
            Some(Source::Mysql(server)) => {
                let name = server.copy(name)?;
                let port = proxy.insert(mysql::proxy::start(server, &name, &log)?).port;
                vec![("{db_port}", port.to_string()), ("{db_name}", name)]
            }
            Some(Source::Sqlite(file)) => {
                proxy = Some(Proxy::for_sqlite(&log)?);
                let path = &copy.insert(file.copy(name, folder)?).path;
                // Backslashes would be escapes in some of the texts this goes into.
                vec![("{db_file}", path.display().to_string().replace('\\', "/"))]
            }
            None => Vec::new(),
        };
        let redis = settings.redis.as_ref();
        let redis = redis.map(|redis| Redis::start(&redis.url, folder, name, &log));
        let redis = redis.transpose()?;
        places.extend(
            redis
                .iter()
                .map(|redis| ("{redis_port}", redis.port().to_string())),
        );
        let database = copy.as_ref().zip(proxy.as_ref());
        let database = database.map(|(copy, proxy)| (copy, proxy.port));
        let app = &settings.app;
        let outside = Outside::start(app, checkout::answers_folder(folder)?, &log)?;
        let follower = Follower::start(app, folder, name, edited, database, &outside)?;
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
        let app = app.map_err(|error| {
            // It could be because of the empty answers.
            let held: Vec<_> = log::held(&log.take_transactions()).into_keys().collect();
            let text = format!("{error:#}\n{}", report::held(&held, true));
            anyhow!("{}", text.trim_end())
        })?;
        let mut session = Session::new(
            app.url.clone(),
            settings.users.clone(),
            settings.app.answer_seconds,
            log.clone(),
        );
        let folders = checkout::own_folders(folder)?.into_iter();
        session.own = folders.map(|folder| (folder, "{folder}")).collect();
        // MySQL puts the name of the database into errors.
        let names = places.iter().filter(|(place, _)| *place == "{db_name}");
        session
            .own
            .extend(names.map(|(place, name)| (name.clone(), *place)));
        // The app was asked this during startup too, and that isn't background work.
        log.set_moment(Moment::ReadyCheck);
        session.get(settings.app.ready_path())?;
        sleep(AFTER_ANSWER);
        log.set_moment(Moment::Idle);
        Ok(Self {
            settings,
            name,
            app,
            proxy,
            redis,
            log,
            follower,
            folder: std::path::absolute(folder)?,
            _copy: copy,
            session,
            most_requests: settings.sent().count(),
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
        sleep(Duration::from_secs(self.settings.idle_seconds));
    }

    /// How long ago it was done with the last request.
    pub fn idle(&self) -> Duration {
        self.idle_since.elapsed()
    }

    /// What it did until now.
    pub fn so_far(&mut self) -> &Run {
        self.run.transactions.extend(self.log.take_transactions());
        &self.run
    }

    /// Stops early if it hangs too often.
    pub fn send_requests(&mut self) -> Result<()> {
        let openapi = self.settings.app.openapi.as_ref();
        self.run.openapi = openapi.map(|path| self.session.get(path)).transpose()?;
        let started = SystemTime::now().duration_since(UNIX_EPOCH)?;
        self.follower.new_notes();
        let total = self.settings.sent().count();
        let requests = self.settings.sent().take(self.most_requests);
        for (index, request) in requests.enumerate() {
            progress::show(self.name, &format!("request {} of {total}", index + 1));
            self.go_to(Moment::Request(index))?;
            let sent = Instant::now();
            self.run.answers.push(self.session.send(request)?);
            self.run.times.push(sent.elapsed());
            let least = match self.long_waits.contains(&index) {
                true => LONG_WAIT,
                false => Duration::ZERO,
            };
            if request.is_socket() {
                self.wait_for_messages(sent, least);
            }
            for message in &request.messages {
                let sent = Instant::now();
                self.session.send_message(request, message)?;
                self.wait_for_messages(sent, least);
            }
            match self.long_waits.contains(&index) {
                true => sleep(LONG_WAIT),
                false => self.wait_until_quiet(request),
            }
            self.log_files(Moment::Request(index));
            if self.session.unanswered == MOST_UNANSWERED {
                break;
            }
        }
        // Java also tells from another thread which lines ran, so that comes later too.
        sleep(LONG_WAIT);
        self.idle_since = Instant::now();
        self.go_to(Moment::After(self.idle_since))?;
        self.log_files(Moment::After(self.idle_since));
        progress::show(self.name, "done");
        let ended = SystemTime::now().duration_since(UNIX_EPOCH)?;
        self.run.started = started.as_secs_f64();
        self.run.seconds = (ended - started).as_secs_f64();
        Ok(())
    }

    fn go_to(&mut self, moment: Moment) -> Result<()> {
        if let Some(redis) = &mut self.redis {
            redis.catch_up()?;
        }
        self.log.set_moment(moment);
        Ok(())
    }

    /// Reads what the app has written by now, since the next request could change it again.
    fn log_files(&mut self, moment: Moment) {
        let done = files::statements(&self.follower.new_notes(), &self.folder);
        self.log.add(done.into_iter().map(|done| Transaction {
            moment,
            statements: vec![done],
        }));
    }

    fn wait_until_quiet(&self, request: &Request) {
        let quiet = match request.send.starts_with("GET ") {
            true => QUIET,
            false => QUIET_AFTER_WRITE,
        };
        let answered = Instant::now();
        while answered.elapsed() < AFTER_ANSWER {
            let last = self.log.last_message().unwrap_or(answered).max(answered);
            if last.elapsed() >= quiet {
                break;
            }
            sleep(Duration::from_millis(1));
        }
    }

    /// On a WebSocket nothing says whether an answer comes, or if there's more after it.
    fn wait_for_messages(&self, sent: Instant, least: Duration) {
        let is_done = || match self.log.last_message().filter(|last| *last > sent) {
            _ if sent.elapsed() < least => false,
            Some(last) => last.elapsed() >= AFTER_ANSWER || sent.elapsed() >= LONGEST_MESSAGES,
            None => sent.elapsed() >= LONG_WAIT,
        };
        while !is_done() {
            sleep(Duration::from_millis(1));
        }
    }

    pub fn stop(self) -> Result<Run> {
        let mut run = self.run;
        drop(self.app);
        let is_sqlite =
            matches!(&self.settings.database, Some(database) if database.file.is_some());
        if is_sqlite && !self.settings.app.uses("{db_file}") && !self.follower.noted("opened") {
            bail!("the app never opened its copy of the database");
        }
        run.followed = self.follower.finish();
        if let Some(proxy) = self.proxy {
            let was_used = proxy.finish();
            if !was_used && !is_sqlite {
                bail!("the app never connected to its copy of the database");
            }
        }
        if let Some(redis) = self.redis {
            run.ignored_redis = !redis.finish()?;
        }
        run.transactions.extend(self.log.take_transactions());
        Ok(run)
    }
}
