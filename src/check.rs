use std::collections::HashSet;
use std::fmt::{self, Display, Formatter};
use std::path::Path;
use std::thread::{self, sleep};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};

use crate::accepted::{self, Accepted};
use crate::cause::{Causes, Parts, Versions};
use crate::compare::{self, Changed, Slower};
use crate::database::Source;
use crate::edits::{self, Edits, Lines};
use crate::log::{self, LATEST};
use crate::notes::{self, Note};
use crate::progress::{self, Progress};
use crate::requests::Answer;
use crate::run::{self, Run, Version};
use crate::settings::Settings;
use crate::status;
use crate::{checkout, endpoints, init, report};

/// Returns the exit code.
pub fn check(config: &Path, against: &str, full: bool) -> Result<u8> {
    let settings = Settings::load(config)?;
    let new_folder = settings.folder(config)?;
    let _lock = checkout::lock(&new_folder)?;
    let old_folder = checkout::check_out(&new_folder, against, &settings.app.share, &[])?;
    let files = checkout::snapshot(&new_folder)?;
    let edits = Edits::between(&new_folder, against, &files, &settings.app.watch)?;
    let parts = Parts::between(&new_folder, against, &files, &settings.app.watch)?;
    let folders = [&*old_folder, &new_folder];
    let accepted = Accepted::load(config, against)?;
    let result = compare_versions(&settings, &new_folder, folders, &edits, &parts, &accepted)?;
    accepted::save(config, &new_folder, &result.changed)?;
    status::save(&new_folder, std::iter::once(&result))?;
    print!("{}", report::text(&result.changed, result.sent, full));
    if !full && report::is_shortened(&result.changed) {
        println!("\nAdd --full to see every change.");
    }
    if result.accepted > 0 {
        println!(
            "\nChanges that aren't listed because you accepted them: {}",
            result.accepted
        );
    }
    print!("{}", report::slower(&result.slower));
    print!(
        "{}",
        if full {
            &result.causes.full
        } else {
            &result.causes.short
        }
    );
    print!("{}", report::already_failed(&result.already_failed, full));
    print!("{}", report::held(&result.held, full));
    if !result.not_run.is_empty() {
        println!("\nNo request ran these edited lines:");
        for line in &result.not_run {
            println!("  {line}");
        }
    }
    if !result.not_followed.is_empty() {
        println!("\nCan't tell if a request ran the edits in these files:");
        for file in &result.not_followed {
            println!("  {file}");
        }
        println!("Edited lines are only followed in {}.", edits::FOLLOWED);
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
    print!(
        "{}",
        worth_knowing(&result.notes, config, &new_folder, full)?
    );
    Ok(
        match (result.is_different(), result.not_checked.is_empty()) {
            (true, _) => 1,
            (false, true) => 0,
            // Some requests couldn't do their job, so "nothing changed" would say too much.
            (false, false) => 2,
        },
    )
}

/// Each one is listed once, or in every run with `full`.
fn worth_knowing(notes: &[Note], config: &Path, project: &Path, full: bool) -> Result<String> {
    let unknown = notes::unknown(notes, config, &checkout::data_folder(project)?)?;
    let shown = if full { notes } else { &unknown };
    if shown.is_empty() {
        return Ok(String::new());
    }
    // Everybody can read the log and the comments of a public project.
    if std::env::var_os("CI").is_some() {
        return Ok(format!(
            "\nNoticed {} problems that can be older than the edit. Run `backend-checker --full` on your \
             own machine to see them.\n",
            shown.len()
        ));
    }
    let once = if full {
        ""
    } else {
        " Listed once, or with --full."
    };
    Ok(format!(
        "\nWorth knowing, whatever the edit does.{once}\n{}",
        notes::text(shown)
    ))
}

pub const ONLY_ONE_STARTED: &str = "the old version runs twice in the same folder, and only one of the \
    two started. `start` can't be a command that also builds the app, such as a dev server. Building \
    belongs in `build`";

pub struct Comparison {
    pub changed: Vec<Changed>,
    /// How many changes were left out, since they're meant to be there.
    pub accepted: usize,
    pub slower: Vec<Slower>,
    /// How many requests there were.
    pub sent: usize,
    /// Why some requests couldn't be compared.
    pub not_checked: Vec<String>,
    /// Edited lines that nothing ran, so the comparison says nothing about them.
    pub not_run: Vec<String>,
    /// Edited files where that isn't known.
    pub not_followed: Vec<String>,
    /// Requests that failed in both versions and aren't meant to.
    pub already_failed: Vec<Failed>,
    /// Calls to other services that were held back, such as
    /// `POST https://api.stripe.com/v1/refunds (2 times)`.
    pub held: Vec<String>,
    pub notes: Vec<Note>,
    openapi: Option<String>,
    causes: Causes,
}

/// A request that fails in both versions.
pub struct Failed {
    /// With the status, such as `GET /notes/{note} as ria (2 times): 500`.
    pub request: String,
    /// The start of the answer from the old version.
    pub answer: String,
}

impl Comparison {
    pub fn report(&self, full: bool) -> String {
        let causes = if full {
            &self.causes.full
        } else {
            &self.causes.short
        };
        report::text(&self.changed, self.sent, full) + &report::slower(&self.slower) + causes
    }

    pub fn is_different(&self) -> bool {
        !self.changed.is_empty() || !self.slower.is_empty()
    }
}

/// Marks an error of the new version, since an edit caused it.
#[derive(Debug)]
struct NewVersion;

impl Display for NewVersion {
    fn fmt(&self, text: &mut Formatter) -> fmt::Result {
        text.write_str("new version")
    }
}

/// How long to look for queries that come after the last request, if nothing else is different.
const LEAST_IDLE: Duration = Duration::from_secs(1);

pub fn compare_versions(
    settings: &Settings,
    project: &Path,
    folders: [&Path; 2],
    edits: &Edits,
    parts: &Parts,
    accepted: &Accepted,
) -> Result<Comparison> {
    let [old_folder, new_folder] = folders;
    let progress = Progress::new("");
    for name in ["old", "new"] {
        progress::show(name, "copying the data");
    }
    let database = settings.open_database(project)?;
    let database = database.as_ref();
    let versions = Versions {
        settings,
        database,
        project,
        folders,
    };
    let runs = run_versions(settings, database, old_folder, new_folder, edits);
    let [old, again, new] = runs.map_err(|error| {
        if !error.is::<NewVersion>() {
            return error;
        }
        match versions.find_what_broke_it(parts) {
            Some(edits) => anyhow!("{error:#}\n{}", edits.trim_end()),
            None => error,
        }
    })?;
    let unchanged = [&old, &again];
    let mut changed = compare::changed(settings, unchanged, unchanged, [&new; 2]);
    let mut slower = compare::slower(settings, &unchanged, &[&new]);
    let unsure = compare::unsure(&changed);
    if !unsure.is_empty() || !slower.is_empty() {
        // Once can be a coincidence. Both run again, since the computer can be busier by now.
        let [third, second] = run_again(settings, database, old_folder, new_folder, &unsure)?;
        changed = compare::changed(settings, unchanged, [&old, &third], [&new, &second]);
        slower = compare::slower(settings, &[&old, &again, &third], &[&new, &second]);
    }
    drop(progress);
    let accepted = accepted.take_out(&mut changed);
    let causes = match changed.is_empty() && slower.is_empty() {
        true => Causes::default(),
        false => versions.find_causes(parts, unchanged, &new, &mut changed, &slower),
    };
    let mut stopped = Vec::new();
    for (name, run) in [("old", &old), ("old", &again), ("new", &new)] {
        stopped.extend(stopped_early(settings, &format!("The {name} version"), run));
    }
    stopped.dedup();
    // The requests that weren't sent could have run them.
    let (not_run, not_followed) = match stopped.is_empty() {
        true => (
            edits::not_run(edits, &old.followed, &new.followed),
            edits::not_followed(edits, &old.followed, &new.followed),
        ),
        false => Default::default(),
    };
    Ok(Comparison {
        changed,
        accepted,
        slower,
        sent: old.answers.len(),
        not_checked: [
            stopped,
            not_saved(settings, &old),
            ignored_redis(&old, &new),
            Vec::from_iter(init::warn_if_shared(settings, project)?),
        ]
        .concat(),
        not_run,
        not_followed,
        already_failed: already_failed(settings, &old, &new),
        held: held(&old, &new),
        notes: notes::find(settings, &old, &new),
        openapi: new.openapi,
        causes,
    })
}

/// Runs the old version twice, since what differs between those two runs isn't a change, and the
/// new one once.
pub fn run_versions(
    settings: &Settings,
    database: Option<&Source>,
    old_folder: &Path,
    new_folder: &Path,
    edits: &Edits,
) -> Result<[Run; 3]> {
    if settings.requests.is_empty() {
        bail!(
            "the settings file has no requests yet. `backend-checker requests` writes some from the \
             app's OpenAPI description, `backend-checker record <port>` records them, and \
             `backend-checker settings` says how to write them yourself"
        );
    }
    let build = |folder, name| {
        progress::show(name, "building");
        checkout::build(&settings.app, folder)
    };
    let mut versions = thread::scope(|scope| -> Result<_> {
        let new = scope.spawn(|| {
            build(new_folder, "new")?;
            Version::run(settings, database, new_folder, "new", &edits.new)
        });
        build(old_folder, "old").context("old version")?;
        let again =
            scope.spawn(|| Version::run(settings, database, old_folder, "again", &Lines::new()));
        let run_old = || -> Result<_> {
            let mut old = Version::start(settings, database, old_folder, "old", &edits.removed)?;
            old.watch();
            old.send_requests()?;
            Ok(old)
        };
        let old = run_old();
        let (again, new) = (again.join().unwrap(), new.join().unwrap());
        Ok([
            old.context("old version")?,
            again.context(ONLY_ONE_STARTED)?,
            new.context(NewVersion)?,
        ])
    })?;
    // They all go on until the last one is done. A scheduled job can look like a changed statement,
    // and one that comes late can still be on its way.
    let total = settings.sent().count();
    loop {
        let idle = versions.each_ref().map(Version::idle);
        let [old, again, new] = versions.each_mut().map(|version| version.so_far());
        let changed = compare::changed(settings, [old, again], [old, again], [new; 2]);
        let has_late = |changed: &[Changed]| changed.iter().any(|request| request.index == total);
        let is_late = has_late(&changed);
        let watched = match is_late {
            true => idle.into_iter().min().unwrap(),
            false => idle[0],
        };
        let is_done = !compare::has_statements(&changed)
            && idle.iter().all(|idle| *idle >= LEAST_IDLE)
            // One that only came in one run of the old version so far looks like a random one.
            && !has_late(&compare::changed(settings, [old; 2], [old; 2], [again; 2]));
        if is_done || watched > LATEST {
            break;
        }
        progress::show("old", "watching for background queries");
        sleep(Duration::from_millis(200));
    }
    let [old, again, new] = stop(versions);
    Ok([old?, again?, new?])
}

/// Stops them at the same time, since that takes a moment.
fn stop<const N: usize>(versions: [Version; N]) -> [Result<Run>; N] {
    thread::scope(|scope| {
        let versions = versions.map(|version| scope.spawn(|| version.stop()));
        versions.map(|version| version.join().unwrap())
    })
}

/// With more unsure requests than this, most of them did change, and the waits would take longer than
/// the requests.
const MOST_UNSURE: usize = 10;

/// Runs both versions once more. It waits longer before and after the requests in `unsure`, to see
/// which statements are theirs.
pub fn run_again(
    settings: &Settings,
    database: Option<&Source>,
    old_folder: &Path,
    new_folder: &Path,
    unsure: &HashSet<usize>,
) -> Result<[Run; 2]> {
    let _progress = Progress::new("second run, ");
    let run = |folder, name| -> Result<_> {
        let mut version = Version::start(settings, database, folder, name, &Lines::new())?;
        if unsure.len() <= MOST_UNSURE {
            let before = |index: &usize| index.saturating_sub(1);
            version.long_waits = unsure | &unsure.iter().map(before).collect();
        }
        version.send_requests()?;
        Ok(version)
    };
    let versions = thread::scope(|scope| -> Result<_> {
        let new = scope.spawn(|| run(new_folder, "new"));
        Ok([run(old_folder, "old")?, new.join().unwrap()?])
    })?;
    if unsure.contains(&settings.sent().count()) {
        sleep(LATEST);
    }
    let [old, new] = stop(versions);
    Ok([old?, new?])
}

/// What to print if a version hung so often that the last requests weren't sent.
pub fn stopped_early(settings: &Settings, name: &str, run: &Run) -> Option<String> {
    let left = settings.sent().count() - run.answers.len();
    (left > 0).then(|| {
        format!(
            "{name} left {} requests without an answer for {} seconds, so the last {left} weren't sent.",
            run::MOST_UNANSWERED, settings.app.answer_seconds
        )
    })
}

/// What an edit does to them after that point can't be seen. The ones that `not_saved` is about
/// aren't listed again.
fn already_failed(settings: &Settings, old: &Run, new: &Run) -> Vec<Failed> {
    let mut failed = Vec::<(String, &Answer, usize)>::new();
    for ((request, old), new) in settings.sent().zip(&old.answers).zip(&new.answers) {
        let is_known = old.status == request.status && old.status.is_some();
        let is_from_another = !old.not_saved.is_empty() || !old.made_up.is_empty();
        if !old.is_failed() || !new.is_failed() || is_known || is_from_another {
            continue;
        }
        let label = request.label();
        let same = failed
            .iter_mut()
            .find(|(other, answer, _)| *other == label && answer.status == old.status);
        match same {
            Some((_, _, times)) => *times += 1,
            None => failed.push((label, old, 1)),
        }
    }
    // Nobody means to get a server error, so the short list has to show those.
    failed.sort_by_key(|(_, old, _)| old.status.is_some_and(|status| status < 500));
    failed
        .into_iter()
        .map(|(label, old, times)| Failed {
            request: format!("{}: {}", report::with_times(&label, times), old.status()),
            answer: old.start(),
        })
        .collect()
}

/// With how often the version did it that did it more often.
fn held(old: &Run, new: &Run) -> Vec<String> {
    let mut calls = log::held(&old.transactions);
    for (call, times) in log::held(&new.transactions) {
        let most = calls.entry(call).or_default();
        *most = times.max(*most);
    }
    let calls = calls.into_iter();
    calls
        .map(|(call, times)| report::with_times(&call, times))
        .collect()
}

/// With another Redis, one version could answer with what another one cached.
fn ignored_redis(old: &Run, new: &Run) -> Vec<String> {
    let text = "The app never connected to the Redis it was given. If it uses another one, the \
                versions share that, and a change can be hidden. Set the variable it reads the \
                address from in [app.env], with {redis_port} as the port. If it doesn't use Redis, \
                remove [redis].";
    let is_ignored = old.ignored_redis && new.ignored_redis;
    is_ignored.then(|| text.into()).into_iter().collect()
}

pub fn not_saved(settings: &Settings, old: &Run) -> Vec<String> {
    let mut texts: Vec<_> = settings
        .sent()
        .zip(&old.answers)
        .filter(|(_, answer)| !answer.not_saved.is_empty())
        .map(|(request, answer)| {
            format!(
                "No {} in the answer to `{}`, so the requests that use it couldn't be checked:\n  {} {}",
                answer.not_saved.join(", "),
                request.send,
                answer.status(),
                answer.start()
            )
        })
        .collect();
    texts.dedup();
    texts
}
