mod accepted;
mod answers;
mod app;
mod auto;
mod cause;
mod check;
mod checkout;
mod commits;
mod compare;
mod database;
mod edits;
mod endpoints;
mod files;
mod find;
mod follow;
mod init;
mod jvm;
mod log;
mod mail;
mod monitor;
mod mysql;
mod notes;
mod outside;
mod parameters;
mod progress;
mod proxy;
mod record;
mod recording;
mod redis;
mod report;
mod requests;
mod routes;
mod run;
mod settings;
mod socket;
mod sql;
mod sqlite;
mod status;
mod switch;
mod values;

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};

const USAGE: &str = "\
Usage: backend-checker [options]
       backend-checker record <port> [--config <file>]
       backend-checker find <commit> [options]
       backend-checker accept [<request>...] [--all] [--note <why>] [--config <file>]
       backend-checker status [--config <file>]
       backend-checker auto [on|off] [--here|--commits]
       backend-checker init
       backend-checker requests [--config <file>]
       backend-checker settings

  init                write a settings file for the backend in this folder
  settings            print what can be in that file, and how to write requests
  requests            write requests for the routes in the app's OpenAPI description
  record <port>       listen on the port your app normally uses and add the requests
                      it gets to the settings file
  find <commit>       go through the commits after this one and name the ones that
                      changed something
  accept <request>    don't list this change again, since it's meant to be there. It
                      takes what the last check found, and --all takes every change
  status              print what the last check found
  auto on             check by itself after an AI tool edits something
  auto off            stop doing that
  --here              turn it on or off in this project only
  --commits           turn it on or off for commits made in a terminal, in this project
  --against <commit>  what to compare your files with (default: HEAD)
  --config <file>     settings file (default: backend-checker.toml)
  --full              print every change of every request
  --version           print the version
  --help              print this text

Exits with 0 if nothing changed, 1 if something did and 2 on an error or if an
answer lacks a value it has to save.";

enum Command {
    Accept,
    Check,
    Find(String),
    Init,
    Requests,
    Record(u16),
    Status,
}

fn main() -> ExitCode {
    #[cfg(windows)]
    app::keep_own_output();
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::from(2)
        }
    }
}

/// Returns the exit code.
fn run() -> Result<u8> {
    app::stop_all_on_ctrl_c()?;
    let mut config = PathBuf::from("backend-checker.toml");
    let mut full = false;
    // The skill of the plugin adds it.
    let mut plugin = false;
    let mut against = String::from("HEAD");
    let mut command = Command::Check;
    let (mut requests, mut all, mut note) = (Vec::new(), false, None);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "record" => {
                let port = args.next().context("record needs a port")?;
                let port = port
                    .parse()
                    .with_context(|| format!("{port} isn't a port"))?;
                command = Command::Record(port);
            }
            "accept" => command = Command::Accept,
            "--all" => all = true,
            "--note" => note = Some(args.next().context("--note needs a text")?),
            "init" => command = Command::Init,
            "settings" => {
                println!("{}", include_str!("../docs/settings.md"));
                return Ok(0);
            }
            "requests" => command = Command::Requests,
            "find" => command = Command::Find(args.next().context("find needs a commit")?),
            "auto" => {
                let (word, place) = (args.next(), args.next());
                let on = match word.as_deref() {
                    None => {
                        println!("{}", switch::text(&std::env::current_dir()?, false)?);
                        return Ok(0);
                    }
                    Some("on") => true,
                    Some("off") => false,
                    Some(other) => bail!("auto is `on` or `off`, not {other}"),
                };
                match place.as_deref() {
                    None => switch::turn(on, false)?,
                    Some("--here") => switch::turn(on, true)?,
                    Some("--commits") => commits::turn(on)?,
                    Some(other) => bail!("unknown option {other}\n\n{USAGE}"),
                }
                return Ok(0);
            }
            // For hooks, so it isn't in the usage. Claude Code gets the text with exit code 2, and
            // the other tools read JSON.
            "auto-asked" => {
                // An error would stop the message from getting to the AI.
                let _ = auto::asked(args.next().as_deref() == Some("--plugin"));
                return Ok(0);
            }
            "auto-check" => {
                let options: Vec<_> = args.collect();
                let has = |name| options.iter().any(|option| option == name);
                return auto::run(has("--json"), has("--plugin"));
            }
            "commit-check" => return commits::run(),
            "status" => command = Command::Status,
            "--plugin" => plugin = true,
            "--against" => against = args.next().context("--against needs a commit")?,
            "--config" => config = args.next().context("--config needs a file")?.into(),
            "--full" => full = true,
            "--version" => {
                println!("backend-checker {}", env!("CARGO_PKG_VERSION"));
                return Ok(0);
            }
            "--help" => {
                println!("{USAGE}");
                return Ok(0);
            }
            request if matches!(command, Command::Accept) && !request.starts_with('-') => {
                requests.push(request.to_string());
            }
            other => bail!("unknown option {other}\n\n{USAGE}"),
        }
    }
    match command {
        Command::Accept => {
            let project = settings::Settings::load(&config)?.folder(&config)?;
            accepted::accept(&config, &project, &requests, all, note).map(|()| 0)
        }
        Command::Check => check::check(&config, &against, full),
        Command::Find(since) => find::find(&config, &since, full),
        Command::Init => init::init(&config).map(|()| 0),
        Command::Requests => routes::add_requests(&config).map(|_| 0),
        Command::Status => status::show(&config, plugin).map(|()| 0),
        Command::Record(port) => record::record(&config, port).map(|()| 0),
    }
}
