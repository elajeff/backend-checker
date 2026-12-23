use std::path::Path;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};

use crate::app::RunningApp;
use crate::checkout;
use crate::database::Source;
use crate::edits::{Followed, Lines};
use crate::follow::Follower;
use crate::proxy::{Proxy, Transaction};
use crate::requests::{Answer, Session};
use crate::settings::Settings;

/// Some apps still send statements after they've answered. They belong to that request.
const AFTER_ANSWER: Duration = Duration::from_millis(50);

/// What the last request still sends after that isn't background work either.
const AFTER_LAST_ANSWER: Duration = Duration::from_millis(500);

/// Where to stop, since an edit that makes one request hang often does it to all of them.
pub const MOST_UNANSWERED: usize = 3;

// `Transaction::request` for the time before the first request, which is 1.
pub const STARTUP: usize = 0;
pub const READY_CHECK: usize = usize::MAX;
pub const IDLE: usize = usize::MAX - 1;

/// What one version did with the requests.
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

impl Run {
    /// Starts the version in `folder` and sends it every request. `idle` is how long to watch it
    /// first, to learn which statements it sends without being asked. `edited` are the lines to
    /// follow. It keeps running until the other end of `stop` is dropped, so a job that runs every
    /// full minute shows up here too, and not only in a version that takes longer.
    pub fn start(
        settings: &Settings,
        database: Option<&Source>,
        folder: &Path,
        name: &str,
        idle: Duration,
        edited: &Lines,
        stop: Option<Receiver<()>>,
    ) -> Result<Self> {
        let copy = database.map(|source| source.copy(name)).transpose()?;
        let proxy = copy
            .as_ref()
            .map(|copy| Proxy::start(copy.port))
            .transpose()?;
        let database = proxy.as_ref().zip(copy.as_ref());
        let follower = Follower::start(&settings.app, folder, name, edited)?;
        let app = RunningApp::start(
            &settings.app,
            folder,
            database.map(|(proxy, copy)| (proxy.port, copy.name.as_str())),
            &follower.env,
        )?;

        let mut session = Session::new(
            &app.url,
            settings.users.clone(),
            settings.app.answer_seconds,
        );
        session.folders = checkout::own_folders(folder)?;
        if let Some(proxy) = &proxy {
            proxy.set_request(READY_CHECK);
            session.get(settings.app.ready_path())?;
            sleep(AFTER_ANSWER);
            proxy.set_request(IDLE);
            sleep(idle);
        }
        let openapi = settings
            .app
            .openapi
            .as_ref()
            .map(|path| session.get(path))
            .transpose()?;
        let started = SystemTime::now().duration_since(UNIX_EPOCH)?;
        let mut answers = Vec::new();
        let mut times = Vec::new();
        'requests: for request in &settings.requests {
            for _ in 0..request.repeat {
                if let Some(proxy) = &proxy {
                    proxy.set_request(answers.len() + 1);
                }
                let sent = Instant::now();
                answers.push(session.send(request)?);
                times.push(sent.elapsed());
                if proxy.is_some() {
                    sleep(AFTER_ANSWER);
                }
                if session.unanswered == MOST_UNANSWERED {
                    break 'requests;
                }
            }
        }
        let seconds = (SystemTime::now().duration_since(UNIX_EPOCH)? - started).as_secs_f64();
        if let Some((stop, proxy)) = stop.as_ref().zip(proxy.as_ref()) {
            proxy.set_request(READY_CHECK);
            if stop.recv_timeout(AFTER_LAST_ANSWER) == Err(RecvTimeoutError::Timeout) {
                proxy.set_request(IDLE);
                let _ = stop.recv();
            }
        }
        // Java tells which lines ran from another thread, so that can come after the answer.
        sleep(AFTER_ANSWER);
        drop(app);
        let followed = follower.finish();

        let transactions = match proxy {
            Some(proxy) => proxy
                .finish()
                .context("the app never connected to its copy of the database")?,
            None => Vec::new(),
        };
        Ok(Self {
            answers,
            times,
            transactions,
            openapi,
            followed,
            started: started.as_secs_f64(),
            seconds,
        })
    }
}
