mod app;
mod compare;
mod database;
mod old;
mod proxy;
mod requests;
mod settings;
mod sql;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;
use std::{iter, thread};

use anyhow::{Context, Result, bail};

use app::RunningApp;
use database::DatabaseCopy;
use proxy::{Proxy, Transaction};
use requests::{Answer, Session};
use settings::Settings;

const USAGE: &str = "\
Usage: backend-checker [options]

  --against <commit>  what to compare your files with (default: HEAD)
  --config <file>     settings file (default: backend-checker.toml)
  --version           print the version
  --help              print this text

Exits with 0 if nothing changed, 1 if something did and 2 on an error.";

fn main() -> ExitCode {
    match run() {
        Ok(false) => ExitCode::SUCCESS,
        Ok(true) => ExitCode::from(1),
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::from(2)
        }
    }
}

/// Returns whether anything changed.
fn run() -> Result<bool> {
    let mut config = PathBuf::from("backend-checker.toml");
    let mut against = String::from("HEAD");
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--against" => against = args.next().context("--against needs a commit")?,
            "--config" => config = args.next().context("--config needs a file")?.into(),
            "--version" => {
                println!("backend-checker {}", env!("CARGO_PKG_VERSION"));
                return Ok(false);
            }
            "--help" => {
                println!("{USAGE}");
                return Ok(false);
            }
            other => bail!("unknown option {other}\n\n{USAGE}"),
        }
    }
    check(&config, &against)
}

fn check(config: &Path, against: &str) -> Result<bool> {
    let settings = Settings::load(config)?;
    let new_folder = std::path::absolute(config)?
        .parent()
        .context("the settings file has no folder")?
        .join(&settings.app.folder);
    let old_folder = old::check_out(&new_folder, against, &settings.app.share)?;

    let (old, new) = thread::scope(|scope| {
        let old = scope.spawn(|| run_version(&settings, &old_folder, "old"));
        let new = run_version(&settings, &new_folder, "new");
        (old.join().unwrap(), new)
    });
    let old = old.context("old version")?;
    let new = new.context("new version")?;

    let sent = settings
        .requests
        .iter()
        .flat_map(|request| iter::repeat_n(request, request.repeat as usize));
    let mut changed = 0;
    for (index, request) in sent.enumerate() {
        let (old_answer, new_answer) = (&old.answers[index], &new.answers[index]);
        if !old_answer.not_saved.is_empty() {
            bail!(
                "no {} in the answer to `{}`: {}",
                old_answer.not_saved.join(", "),
                request.send,
                old_answer.body
            );
        }
        let mut lines = compare::answers(old_answer, new_answer);
        lines.extend(compare::statements(
            index + 1,
            &old.transactions,
            &new.transactions,
        ));
        if !lines.is_empty() {
            changed += 1;
            println!("{}", request.label());
            for line in lines {
                println!("  {line}");
            }
            println!();
        }
    }
    println!("{changed} of {} requests changed", old.answers.len());
    Ok(changed > 0)
}

struct Run {
    answers: Vec<Answer>,
    transactions: Vec<Transaction>,
}

fn run_version(settings: &Settings, folder: &Path, version: &str) -> Result<Run> {
    // Some apps still send statements after they've answered. They belong to that request.
    const AFTER_ANSWER: Duration = Duration::from_millis(50);

    RunningApp::build(&settings.app, folder)?;
    let copy = settings
        .database
        .as_ref()
        .map(|database| DatabaseCopy::create(&database.url, version))
        .transpose()?;
    let proxy = copy
        .as_ref()
        .map(|copy| Proxy::start(copy.port))
        .transpose()?;
    let database = proxy.as_ref().zip(copy.as_ref());
    let app = RunningApp::start(
        &settings.app,
        folder,
        database.map(|(proxy, copy)| (proxy.port, copy.name.as_str())),
    )?;

    let mut session = Session::new(&app.url, &settings.users);
    let mut answers = Vec::new();
    for request in &settings.requests {
        for _ in 0..request.repeat {
            if let Some(proxy) = &proxy {
                proxy.set_request(answers.len() + 1);
            }
            answers.push(session.send(request)?);
            if proxy.is_some() {
                thread::sleep(AFTER_ANSWER);
            }
        }
    }
    drop(app);

    let transactions = match proxy {
        Some(proxy) => proxy
            .finish()
            .context("the app never connected to its copy of the database")?,
        None => Vec::new(),
    };
    Ok(Run {
        answers,
        transactions,
    })
}
