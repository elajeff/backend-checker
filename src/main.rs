mod app;
mod auto;
mod checkout;
mod compare;
mod database;
mod edits;
mod endpoints;
mod find;
mod follow;
mod init;
mod jvm;
mod parameters;
mod proxy;
mod record;
mod recording;
mod report;
mod requests;
mod run;
mod settings;
mod sql;
mod switch;
mod values;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc;
use std::time::Duration;
use std::{iter, thread};

use anyhow::{Context, Result, anyhow, bail};

use compare::{Difference, Kind};
use database::Source;
use edits::{Edits, Lines};
use run::Run;
use settings::{Request, Settings};

const USAGE: &str = "\
Usage: backend-checker [options]
       backend-checker record <port> [--config <file>]
       backend-checker find <commit> [options]
       backend-checker auto [on|off] [--here]
       backend-checker init
       backend-checker settings

  init                write a settings file for the backend in this folder
  settings            print what can be in that file, and how to write requests
  record <port>       listen on the port your app normally uses and add the requests
                      it gets to the settings file
  find <commit>       go through the commits after this one and name the ones that
                      changed something
  auto on             check by itself after an AI tool edits something
  auto off            stop doing that
  --here              turn it on or off in this project only
  --against <commit>  what to compare your files with (default: HEAD)
  --config <file>     settings file (default: backend-checker.toml)
  --full              print every change of every request
  --version           print the version
  --help              print this text

Exits with 0 if nothing changed, 1 if something did and 2 on an error or if an
answer lacks a value it has to save.";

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
    let mut against = String::from("HEAD");
    let mut record_port = None;
    let mut find_since = None;
    let mut init = false;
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
            "init" => init = true,
            "settings" => {
                println!("{}", include_str!("../docs/settings.md"));
                return Ok(0);
            }
            "find" => find_since = Some(args.next().context("find needs a commit")?),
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
            // For hooks, so it isn't in the usage. Claude Code gets the text with exit code 2, and
            // the other tools read JSON.
            "auto-check" => return auto::run(args.next().as_deref() == Some("--json")),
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
            other => bail!("unknown option {other}\n\n{USAGE}"),
        }
    }
    if init {
        init::init(&config)?;
        return Ok(0);
    }
    if let Some(port) = record_port {
        record::record(&config, port)?;
        return Ok(0);
    }
    if let Some(since) = find_since {
        return Ok(find::find(&config, &since, full)?.into());
    }
    check(&config, &against, full)
}

/// Returns the exit code.
fn check(config: &Path, against: &str, full: bool) -> Result<u8> {
    let settings = Settings::load(config)?;
    let new_folder = settings.folder(config)?;
    let _lock = checkout::lock(&new_folder)?;
    let old_folder = checkout::check_out(&new_folder, against, &settings.app.share, None)?;
    let files = checkout::snapshot(&new_folder)?;
    let edits = Edits::between(&new_folder, against, &files, &settings.app.watch)?;
    let result = compare_versions(&settings, &new_folder, &old_folder, &new_folder, &edits)?;
    print!("{}", report::text(&result.changed, result.sent, full));
    if !full && report::is_shortened(&result.changed) {
        println!("\nAdd --full to see every change.");
    }
    print!("{}", report::slower(&result.slower));
    if !result.not_run.is_empty() {
        println!("\nNo request ran these edited lines:");
        for line in &result.not_run {
            println!("  {line}");
        }
    }
    if let Some(openapi) = &result.openapi {
        let (names, total) = endpoints::unchecked(openapi, &settings.requests)?;
        if !names.is_empty() {
            println!("\nNo request for {} of {total} endpoints:", names.len());
            for name in names {
                println!("  {name}");
            }
        }
    }
    for text in &result.not_checked {
        println!("\n{text}");
    }
    Ok(
        match (result.is_different(), result.not_checked.is_empty()) {
            (true, _) => 1,
            (false, true) => 0,
            // Some requests couldn't do their job, so "nothing changed" would say too much.
            (false, false) => 2,
        },
    )
}

const ONLY_ONE_STARTED: &str = "the old version runs twice in the same folder, and only one of the \
    two started. `start` can't be a command that also builds the app, such as a dev server. Building \
    belongs in `build`";

struct Comparison {
    changed: Vec<report::Changed>,
    slower: Vec<report::Slower>,
    /// How many requests there were.
    sent: usize,
    /// Why some requests couldn't be compared.
    not_checked: Vec<String>,
    /// Edited lines that nothing ran, so the comparison says nothing about them.
    not_run: Vec<String>,
    openapi: Option<String>,
}

impl Comparison {
    fn is_different(&self) -> bool {
        !self.changed.is_empty() || !self.slower.is_empty()
    }
}

fn compare_versions(
    settings: &Settings,
    project: &Path,
    old_folder: &Path,
    new_folder: &Path,
    edits: &Edits,
) -> Result<Comparison> {
    if settings.requests.is_empty() {
        bail!(
            "the settings file has no requests yet. Record some with `backend-checker record <port>`, \
             or write them yourself. `backend-checker settings` says how"
        );
    }
    let database = settings.open_database(project)?;
    let [old, again, new] =
        run_versions(settings, database.as_ref(), old_folder, new_folder, edits)?;
    let changed = changed_requests(settings, &old, &new, [&old, &again]);
    let mut slower = slower_requests(settings, [&old, &again], &[&new]);
    if !slower.is_empty() {
        // Once can be a coincidence.
        let (none, lines) = (Duration::ZERO, Lines::new());
        let second = Run::start(
            settings,
            database.as_ref(),
            new_folder,
            "new",
            none,
            &lines,
            None,
        )?;
        slower = slower_requests(settings, [&old, &again], &[&new, &second]);
    }
    let mut stopped = Vec::new();
    for (name, run) in [("old", &old), ("old", &again), ("new", &new)] {
        stopped.extend(stopped_early(settings, &format!("The {name} version"), run));
    }
    stopped.dedup();
    // The requests that weren't sent could have run them.
    let not_run = match stopped.is_empty() {
        true => edits::not_run(edits, &old.followed, &new.followed),
        false => Vec::new(),
    };
    Ok(Comparison {
        changed,
        slower,
        sent: old.answers.len(),
        not_checked: [stopped, not_saved(settings, &old)].concat(),
        not_run,
        openapi: new.openapi,
    })
}

/// Runs the old version twice, since what differs between those two runs isn't a change, and the
/// new one once.
fn run_versions(
    settings: &Settings,
    database: Option<&Source>,
    old_folder: &Path,
    new_folder: &Path,
    edits: &Edits,
) -> Result<[Run; 3]> {
    let build = |folder| checkout::build(&settings.app, folder);
    let idle = Duration::from_secs(settings.idle_seconds);
    let nothing = Lines::new();
    let run = |folder, name, idle, lines, stop| {
        Run::start(settings, database, folder, name, idle, lines, stop)
    };
    let (new_is_running, stop) = mpsc::channel();
    let (old, again, new) = thread::scope(|scope| {
        let new = scope.spawn(move || {
            let _new_is_running = new_is_running;
            build(new_folder)?;
            run(new_folder, "new", Duration::ZERO, &edits.new, None)
        });
        if let Err(error) = build(old_folder) {
            return (Err(error), Err(anyhow!("not started")), new.join().unwrap());
        }
        let again = scope.spawn(|| run(old_folder, "again", Duration::ZERO, &nothing, None));
        let old = run(old_folder, "old", idle, &edits.removed, Some(stop));
        (old, again.join().unwrap(), new.join().unwrap())
    });
    let old = old.context("old version")?;
    let again = again.context(ONLY_ONE_STARTED)?;
    let new = new.context("new version")?;
    Ok([old, again, new])
}

/// What to print if a version hung so often that the last requests weren't sent.
fn stopped_early(settings: &Settings, name: &str, run: &Run) -> Option<String> {
    let left = sent(settings).count() - run.answers.len();
    (left > 0).then(|| {
        format!(
            "{name} left {} requests without an answer for {} seconds, so the last {left} weren't sent.",
            run::MOST_UNANSWERED, settings.app.answer_seconds
        )
    })
}

fn not_saved(settings: &Settings, old: &Run) -> Vec<String> {
    let mut texts: Vec<_> = sent(settings)
        .zip(&old.answers)
        .filter(|(_, answer)| !answer.not_saved.is_empty())
        .map(|(request, answer)| {
            format!(
                "No {} in the answer to `{}`, so the requests that use it couldn't be checked:\n  {} {}",
                answer.not_saved.join(", "),
                request.send,
                answer.status(),
                compare::cut(&answer.body)
            )
        })
        .collect();
    texts.dedup();
    texts
}

/// What `new` did differently, without what also differs between the two runs in `unchanged`.
fn changed_requests(
    settings: &Settings,
    old: &Run,
    new: &Run,
    unchanged: [&Run; 2],
) -> Vec<report::Changed> {
    let [first, second] = unchanged;
    let background = compare::background(unchanged, &[first, second, old, new]);
    let fixed = values::shared_ids(first, second);
    let noise = compare::runs(first, second, &fixed, &background);
    let found = compare::runs(old, new, &fixed, &background);
    // What changes by itself, such as a password hash, the time an answer took or the order of a
    // set, does so in every request, and it can still be the same twice in one of them.
    let is_random = |change: &&Difference| {
        matches!(change.kind, Kind::Value { .. } | Kind::Header | Kind::Order)
    };
    let random: HashSet<_> = noise
        .iter()
        .flatten()
        .filter(is_random)
        .map(|change| change.place.clone())
        .collect();
    let mut changed = Vec::new();
    let answers = old.answers.iter().zip(&new.answers);
    for (((request, mut changes), noise), (old, new)) in
        sent(settings).zip(found).zip(noise).zip(answers)
    {
        changes.retain(|change| {
            noise.iter().all(|other| other.place != change.place) && !random.contains(&change.place)
        });
        if !changes.is_empty() {
            let mut missing = new.made_up.clone();
            missing.retain(|name| !old.made_up.contains(name));
            changed.push(report::Changed {
                request: request.label(),
                changes,
                missing,
            });
        }
    }
    changed
}

/// The requests that took three times as long and 100 ms longer in every run of the new version
/// than in both runs of the old one. A busy computer can do less than that to unchanged code.
fn slower_requests(settings: &Settings, old: [&Run; 2], new: &[&Run]) -> Vec<report::Slower> {
    let mut slower = Vec::<report::Slower>::new();
    for (index, request) in sent(settings).enumerate() {
        let time = |run: &&Run| run.times.get(index).copied();
        let old = old.iter().filter_map(time).max();
        let new_time = new.iter().filter_map(time).min();
        let (Some(old), Some(new_time)) = (old, new_time) else {
            break;
        };
        let request = request.label();
        let is_slower = new_time > old * 3 && new_time > old + Duration::from_millis(100);
        // One without an answer is a change already, and one that's repeated is listed once.
        if is_slower
            && new[0].answers[index].status.is_some()
            && slower.iter().all(|other| other.request != request)
        {
            slower.push(report::Slower {
                request,
                old,
                new: new_time,
            });
        }
    }
    slower
}

fn sent(settings: &Settings) -> impl Iterator<Item = &Request> {
    let requests = settings.requests.iter();
    requests.flat_map(|request| iter::repeat_n(request, request.repeat as usize))
}
