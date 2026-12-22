mod app;
mod compare;
mod database;
mod old;
mod requests;
mod settings;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::{iter, thread};

use anyhow::{Context, Result, bail};

use app::RunningApp;
use database::DatabaseCopy;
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
        let old = scope.spawn(|| answers(&settings, &old_folder, "old"));
        let new = answers(&settings, &new_folder, "new");
        (old.join().unwrap(), new)
    });
    let old = old.context("old version")?;
    let new = new.context("new version")?;

    let sent = settings
        .requests
        .iter()
        .flat_map(|request| iter::repeat_n(request, request.repeat as usize));
    let mut changed = 0;
    for ((request, old), new) in sent.zip(&old).zip(&new) {
        if !old.not_saved.is_empty() {
            bail!(
                "no {} in the answer to `{}`: {}",
                old.not_saved.join(", "),
                request.send,
                old.body
            );
        }
        let lines = compare::answers(old, new);
        if !lines.is_empty() {
            changed += 1;
            println!("{}", request.label());
            for line in lines {
                println!("  {line}");
            }
            println!();
        }
    }
    println!("{changed} of {} requests changed", old.len());
    Ok(changed > 0)
}

fn answers(settings: &Settings, folder: &Path, version: &str) -> Result<Vec<Answer>> {
    RunningApp::build(&settings.app, folder)?;
    let database = settings
        .database
        .as_ref()
        .map(|database| DatabaseCopy::create(&database.url, version))
        .transpose()?;
    let app = RunningApp::start(&settings.app, folder, database.as_ref())?;
    let mut session = Session::new(&app.url, &settings.users);
    let mut answers = Vec::new();
    for request in &settings.requests {
        for _ in 0..request.repeat {
            answers.push(session.send(request)?);
        }
    }
    Ok(answers)
}
