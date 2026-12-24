use std::collections::HashSet;
use std::path::Path;
use std::thread;

use anyhow::{Context, Result, anyhow, bail};

use crate::compare::{self, Changed, Slower};
use crate::database::Source;
use crate::edits::{self, Edits, Lines};
use crate::progress::{self, Progress};
use crate::requests::Answer;
use crate::run::{self, Run, Version};
use crate::settings::Settings;
use crate::{checkout, endpoints, report};

/// Returns the exit code.
pub fn check(config: &Path, against: &str, full: bool) -> Result<u8> {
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
    print!("{}", report::already_failed(&result.already_failed, full));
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

pub const ONLY_ONE_STARTED: &str = "the old version runs twice in the same folder, and only one of the \
    two started. `start` can't be a command that also builds the app, such as a dev server. Building \
    belongs in `build`";

pub struct Comparison {
    pub changed: Vec<Changed>,
    pub slower: Vec<Slower>,
    /// How many requests there were.
    pub sent: usize,
    /// Why some requests couldn't be compared.
    pub not_checked: Vec<String>,
    /// Edited lines that nothing ran, so the comparison says nothing about them.
    pub not_run: Vec<String>,
    /// Requests that failed in both versions and aren't meant to.
    pub already_failed: Vec<Failed>,
    openapi: Option<String>,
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
        report::text(&self.changed, self.sent, full) + &report::slower(&self.slower)
    }

    pub fn is_different(&self) -> bool {
        !self.changed.is_empty() || !self.slower.is_empty()
    }
}

pub fn compare_versions(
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
    let _progress = Progress::new("");
    for name in ["old", "new"] {
        progress::show(name, "copying the data");
    }
    let database = settings.open_database(project)?;
    let [old, again, new] =
        run_versions(settings, database.as_ref(), old_folder, new_folder, edits)?;
    let changed = compare::changed(settings, &old, &new, [&old, &again]);
    let mut slower = compare::slower(settings, &[&old, &again], &[&new]);
    if !slower.is_empty() {
        // Once can be a coincidence. Both run again, since the computer can be busier by now.
        let [third, second] = run_again(
            settings,
            database.as_ref(),
            old_folder,
            new_folder,
            &HashSet::new(),
        )?;
        slower = compare::slower(settings, &[&old, &again, &third], &[&new, &second]);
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
        already_failed: already_failed(settings, &old, &new),
        openapi: new.openapi,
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
    let build = |folder, name| {
        progress::show(name, "building");
        checkout::build(&settings.app, folder)
    };
    let start_old = || -> Result<Version> {
        let mut old = Version::start(settings, database, old_folder, "old", &edits.removed)?;
        old.watch();
        old.send_requests()?;
        Ok(old)
    };
    let (old, again, new) = thread::scope(|scope| {
        let new = scope.spawn(|| {
            build(new_folder, "new")?;
            Run::new(settings, database, new_folder, "new", &edits.new)
        });
        if let Err(error) = build(old_folder, "old") {
            return (Err(error), Err(anyhow!("not started")), new.join().unwrap());
        }
        let again =
            scope.spawn(|| Run::new(settings, database, old_folder, "again", &Lines::new()));
        let old = start_old();
        if let Ok(old) = &old {
            old.watch_until(|| again.is_finished() && new.is_finished());
        }
        let (again, new) = (again.join().unwrap(), new.join().unwrap());
        let old = old.and_then(|mut old| {
            if let (Ok(again), Ok(new)) = (&again, &new) {
                let so_far = old.so_far();
                let changed = |run, unchanged| compare::changed(settings, so_far, run, unchanged);
                // A scheduled job can look like a changed statement, or like one that came late.
                if compare::has_statements(&changed(new, [so_far, again]))
                    || !compare::moved(&changed(again, [so_far, so_far])).is_empty()
                {
                    progress::show("old", "watching for scheduled jobs");
                    old.watch_after_change();
                }
            }
            old.stop()
        });
        (old, again, new)
    });
    let mut old = old.context("old version")?;
    let mut again = again.context(ONLY_ONE_STARTED)?;
    let mut new = new.context("new version")?;
    // A statement that moved to a later request can also have come late, and a longer wait tells.
    let moved = |run, unchanged| compare::moved(&compare::changed(settings, &old, run, unchanged));
    let moved = &moved(&again, [&old, &old]) | &moved(&new, [&old, &again]);
    if !moved.is_empty() {
        let [third, second] = run_again(settings, database, old_folder, new_folder, &moved)?;
        compare::align(&mut old, &third, &moved);
        compare::align(&mut again, &third, &moved);
        compare::align(&mut new, &second, &moved);
    }
    Ok([old, again, new])
}

/// Runs both versions once more. It waits longer after the requests in `long_waits`, to see which
/// statements are theirs.
pub fn run_again(
    settings: &Settings,
    database: Option<&Source>,
    old_folder: &Path,
    new_folder: &Path,
    long_waits: &HashSet<usize>,
) -> Result<[Run; 2]> {
    let _progress = Progress::new("second run, ");
    let run = |folder, name| {
        let mut version = Version::start(settings, database, folder, name, &Lines::new())?;
        version.long_waits = long_waits.clone();
        version.send_requests()?;
        version.stop()
    };
    thread::scope(|scope| {
        let new = scope.spawn(|| run(new_folder, "new"));
        let old = run(old_folder, "old")?;
        Ok([old, new.join().unwrap()?])
    })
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
            answer: compare::cut(&old.body),
        })
        .collect()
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
                compare::cut(&answer.body)
            )
        })
        .collect();
    texts.dedup();
    texts
}
