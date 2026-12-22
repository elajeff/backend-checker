mod app;
mod requests;
mod settings;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use anyhow::{Context, Result, bail};

use app::RunningApp;
use requests::Session;
use settings::Settings;

const USAGE: &str = "\
Usage: backend-checker [options]

  --config <file>   settings file (default: backend-checker.toml)
  --version         print the version
  --help            print this text";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::from(2)
        }
    }
}

fn run() -> Result<()> {
    let mut config = PathBuf::from("backend-checker.toml");
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" => config = args.next().context("--config needs a file")?.into(),
            "--version" => {
                println!("backend-checker {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            other => bail!("unknown option {other}\n\n{USAGE}"),
        }
    }
    check(&config)
}

fn check(config: &Path) -> Result<()> {
    let settings = Settings::load(config)?;
    let folder = std::path::absolute(config)?
        .parent()
        .context("the settings file has no folder")?
        .join(&settings.app.folder);

    RunningApp::build(&settings.app, &folder)?;
    let started = Instant::now();
    let app = RunningApp::start(&settings.app, &folder)?;
    println!(
        "{} is ready after {:.1}s",
        app.url,
        started.elapsed().as_secs_f32()
    );

    let mut session = Session::new(&app.url, &settings.users);
    for request in &settings.requests {
        for _ in 0..request.repeat {
            let answer = session.send(request)?;
            let status = answer
                .status
                .map_or("no answer".into(), |status| status.to_string());
            println!("{status} {}", request.label());
            if !answer.not_saved.is_empty() {
                bail!(
                    "no {} in the answer to `{}`: {}",
                    answer.not_saved.join(", "),
                    request.send,
                    answer.body
                );
            }
        }
    }
    Ok(())
}
