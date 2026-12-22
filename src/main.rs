mod app;
mod auto;
mod checkout;
mod compare;
mod database;
mod endpoints;
mod proxy;
mod record;
mod recording;
mod report;
mod requests;
mod run;
mod settings;
mod sql;
mod switch;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;
use std::{iter, thread};

use anyhow::{Context, Result, anyhow, bail};

use app::RunningApp;
use run::Run;
use settings::Settings;

const USAGE: &str = "\
Usage: backend-checker [options]
       backend-checker record <port> [--config <file>]
       backend-checker auto [on|off] [--here]

  record <port>       listen on the port your app normally uses and add the requests
                      it gets to the settings file
  auto on             check by itself after Claude Code edits something
  auto off            stop doing that
  --here              turn it on or off in this project only
  --against <commit>  what to compare your files with (default: HEAD)
  --config <file>     settings file (default: backend-checker.toml)
  --sql               print every changed statement in full
  --version           print the version
  --help              print this text

Exits with 0 if nothing changed, 1 if something did and 2 on an error.";

fn main() -> ExitCode {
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
    let mut config = PathBuf::from("backend-checker.toml");
    let mut full_sql = false;
    let mut against = String::from("HEAD");
    let mut record_port = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "record" => {
                let port = args.next().context("record needs a port")?;
                record_port = Some(
                    port.parse()
                        .with_context(|| format!("{port} isn't a port"))?,
                );
            }
            "auto" => {
                let (word, place) = (args.next(), args.next());
                let only_here = match place.as_deref() {
                    None => false,
                    Some("--here") => true,
                    Some(other) => bail!("unknown option {other}\n\n{USAGE}"),
                };
                match word.as_deref() {
                    None => switch::show()?,
                    Some("on") => switch::turn(true, only_here)?,
                    Some("off") => switch::turn(false, only_here)?,
                    Some(other) => bail!("auto is `on` or `off`, not {other}"),
                }
                return Ok(0);
            }
            // For hooks, so it isn't in the usage. Exit code 2 is how Claude Code gets the text.
            "auto-check" => {
                return Ok(
                    match auto::run().context("the automatic check didn't work")? {
                        Some(text) => {
                            eprintln!("{text}");
                            2
                        }
                        None => 0,
                    },
                );
            }
            "--against" => against = args.next().context("--against needs a commit")?,
            "--config" => config = args.next().context("--config needs a file")?.into(),
            "--sql" => full_sql = true,
            "--version" => {
                println!("backend-checker {}", env!("CARGO_PKG_VERSION"));
                return Ok(0);
            }
            "--help" => {
                println!("{USAGE}");
                return Ok(0);
            }
            other => bail!("unknown option {other}\n\n{USAGE}"),
        }
    }
    if let Some(port) = record_port {
        record::record(&config, port)?;
        return Ok(0);
    }
    Ok(check(&config, &against, full_sql)?.into())
}

/// Returns whether anything changed.
fn check(config: &Path, against: &str, full_sql: bool) -> Result<bool> {
    let settings = Settings::load(config)?;
    let new_folder = settings.folder(config)?;
    let _lock = checkout::lock(&new_folder)?;
    let old_folder = checkout::check_out(&new_folder, against, &settings.app.share, "old")?;
    let result = compare_versions(&settings, &old_folder, &new_folder, full_sql)?;
    print!("{}", result.report);
    if let Some(openapi) = &result.openapi {
        let (names, total) = endpoints::unchecked(openapi, &settings.requests)?;
        if !names.is_empty() {
            println!("\nNo request for {} of {total} endpoints:", names.len());
            for name in names {
                println!("  {name}");
            }
        }
    }
    Ok(result.changed)
}

struct Comparison {
    changed: bool,
    report: String,
    openapi: Option<String>,
}

fn compare_versions(
    settings: &Settings,
    old_folder: &Path,
    new_folder: &Path,
    full_sql: bool,
) -> Result<Comparison> {
    let build = |folder| RunningApp::build(&settings.app, folder);
    let idle = Duration::from_secs(settings.idle_seconds);
    // The old version runs twice, and what differs between those two runs isn't a change.
    let (old, again, new) = thread::scope(|scope| {
        let new = scope.spawn(|| {
            build(new_folder)?;
            Run::start(settings, new_folder, "new", Duration::ZERO)
        });
        if let Err(error) = build(old_folder) {
            return (Err(error), Err(anyhow!("not started")), new.join().unwrap());
        }
        let again = scope.spawn(|| Run::start(settings, old_folder, "again", Duration::ZERO));
        let old = Run::start(settings, old_folder, "old", idle);
        (old, again.join().unwrap(), new.join().unwrap())
    });
    let old = old.context("old version")?;
    let again = again.context("old version, second run")?;
    let new = new.context("new version")?;
    let background = compare::background(&[&old, &again, &new]);

    let sent = settings
        .requests
        .iter()
        .flat_map(|request| iter::repeat_n(request, request.repeat as usize));
    let mut changed = Vec::new();
    for (index, request) in sent.enumerate() {
        let old_answer = &old.answers[index];
        if !old_answer.not_saved.is_empty() {
            bail!(
                "no {} in the answer to `{}`: {}",
                old_answer.not_saved.join(", "),
                request.send,
                old_answer.body
            );
        }
        let noise = compare::runs(index, &old, &again, &background);
        let mut changes = compare::runs(index, &old, &new, &background);
        changes.retain(|change| noise.iter().all(|other| other.place != change.place));
        if !changes.is_empty() {
            changed.push((request.label(), changes));
        }
    }
    Ok(Comparison {
        changed: !changed.is_empty(),
        report: report::text(changed, old.answers.len(), full_sql),
        openapi: new.openapi,
    })
}
