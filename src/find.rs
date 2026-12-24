use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::thread::sleep;

use anyhow::{Result, bail};

use crate::check;
use crate::checkout::{self, git};
use crate::compare::{self, Changed, Runs};
use crate::database::Source;
use crate::edits::{Edits, Lines};
use crate::progress::Progress;
use crate::proxy::LATEST;
use crate::report;
use crate::run::{Run, Version};
use crate::settings::Settings;

struct Commit {
    id: String,
    /// Short id and subject.
    title: String,
}

struct Search<'a> {
    settings: &'a Settings,
    database: Option<&'a Source>,
    project: PathBuf,
    /// Two runs of the first commit. What differs between them isn't a change.
    unchanged: [Run; 2],
    /// Ids of commits that don't build or start.
    broken: HashSet<String>,
    full: bool,
}

/// Prints which commits after `since` changed something, and what. Returns whether any did.
pub fn find(config: &Path, since: &str, full: bool) -> Result<bool> {
    let settings = Settings::load(config)?;
    let project = settings.folder(config)?;
    let _lock = checkout::lock(&project)?;
    let commits = commits(&project, since, &settings.app.watch)?;
    let Some(last) = commits.last() else {
        println!("No edits since {since}.");
        return Ok(false);
    };

    let share = &settings.app.share;
    let old_folder = checkout::check_out(&project, since, share, None)?;
    let new_folder = checkout::check_out(&project, &last.id, share, Some(&old_folder))?;
    eprintln!("Running {since} and {}", last.title);
    let database = settings.open_database(&project)?;
    let progress = Progress::new("");
    let [old, again, new] = check::run_versions(
        &settings,
        database.as_ref(),
        &old_folder,
        &new_folder,
        &Edits::default(),
    )?;
    drop(progress);
    for text in check::not_saved(&settings, &old) {
        eprintln!("{text}");
    }
    for (name, run) in [(since, &old), (since, &again), (&last.title, &new)] {
        print_stopped(&settings, name, run);
    }
    let mut search = Search {
        settings: &settings,
        database: database.as_ref(),
        project,
        unchanged: [old.clone(), again],
        broken: HashSet::new(),
        full,
    };
    let has_changed = search.between(since, &old, &commits, &new)?;
    if !has_changed {
        println!("Nothing changed since {since}.");
    }
    Ok(has_changed)
}

/// The commits after `since`, oldest first, and then the edits that aren't committed.
fn commits(project: &Path, since: &str, watch: &[String]) -> Result<Vec<Commit>> {
    if git(project, &["merge-base", "--is-ancestor", since, "HEAD"]).is_err() {
        bail!("{since} isn't an earlier commit of this branch");
    }
    let watch: Vec<_> = watch.iter().map(String::as_str).collect();
    let range = format!("{since}..HEAD");
    let log = [
        "log",
        "--reverse",
        "--first-parent",
        "--format=%H %h %s",
        &range,
        "--",
    ];
    let log = git(project, &[&log, &watch[..]].concat())?;
    let mut commits: Vec<_> = log
        .lines()
        .filter_map(|line| line.split_once(' '))
        .map(|(id, title)| Commit {
            id: id.into(),
            title: title.into(),
        })
        .collect();
    let files = checkout::snapshot(project)?;
    let diff = ["diff", "--name-only", "HEAD", &files, "--"];
    if !git(project, &[&diff, &watch[..]].concat())?.is_empty() {
        commits.push(Commit {
            id: files,
            title: "edits that aren't committed".into(),
        });
    }
    Ok(commits)
}

impl Search<'_> {
    fn changed(&self, old: &Run, new: &Run) -> Vec<Changed> {
        self.repeated([old; 2], [new; 2])
    }

    /// With a second run of both.
    fn repeated(&self, old: Runs, new: Runs) -> Vec<Changed> {
        compare::changed(self.settings, self.unchanged.each_ref(), old, new)
    }

    /// `old` is a run of `since`, the commit just before `commits`, and `new` is a run of the last
    /// of them. Returns whether any of them changed something.
    fn between(&mut self, since: &str, old: &Run, commits: &[Commit], new: &Run) -> Result<bool> {
        let mut changed = self.changed(old, new);
        if changed.is_empty() {
            return Ok(false);
        }
        // What comes after the last request takes longer to see.
        let is_late = changed
            .iter()
            .any(|request| request.index == old.answers.len());
        let middle = self.run_middle(&commits[..commits.len() - 1], is_late)?;
        if let Some((index, middle)) = middle {
            let first = self.between(since, old, &commits[..=index], &middle)?;
            let since = &commits[index].id;
            let second = self.between(since, &middle, &commits[index + 1..], new)?;
            return Ok(first || second);
        }
        let unsure = compare::unsure(&changed);
        if !unsure.is_empty() {
            let last = &commits[commits.len() - 1];
            eprintln!("Running {} and the one before it again", last.title);
            let old_folder = self.build(since, None)?;
            let new_folder = self.build(&last.id, Some(&old_folder))?;
            let [third, second] = check::run_again(
                self.settings,
                self.database,
                &old_folder,
                &new_folder,
                &unsure,
            )?;
            changed = self.repeated([old, &third], [new, &second]);
        }
        if changed.is_empty() {
            return Ok(false);
        }
        if commits.len() > 1 {
            println!("One of these, since only the last one runs:");
        }
        for commit in commits {
            println!("{}", commit.title);
        }
        let report = report::text(&changed, old.answers.len(), self.full);
        println!("\n{report}");
        Ok(true)
    }

    fn build(&self, commit: &str, in_use: Option<&Path>) -> Result<PathBuf> {
        let app = &self.settings.app;
        let folder = checkout::check_out(&self.project, commit, &app.share, in_use)?;
        checkout::build(app, &folder)?;
        Ok(folder)
    }

    /// Runs the commit closest to the middle that works. Returns its index too.
    fn run_middle(&mut self, commits: &[Commit], is_late: bool) -> Result<Option<(usize, Run)>> {
        let mut order: Vec<_> = (0..commits.len()).collect();
        order.sort_by_key(|index| index.abs_diff(commits.len() / 2));
        for index in order {
            let commit = &commits[index];
            if self.broken.contains(&commit.id) {
                continue;
            }
            eprintln!("Running {}", commit.title);
            let run = self.build(&commit.id, None).and_then(|folder| {
                let (settings, database) = (self.settings, self.database);
                let run = Version::run(settings, database, &folder, "old", &Lines::new())?;
                if is_late {
                    sleep(LATEST);
                }
                run.stop()
            });
            match run {
                Ok(run) => {
                    print_stopped(self.settings, &commit.title, &run);
                    return Ok(Some((index, run)));
                }
                Err(error) => {
                    eprintln!("Skipped, it doesn't run: {error:#}");
                    self.broken.insert(commit.id.clone());
                }
            }
        }
        Ok(None)
    }
}

fn print_stopped(settings: &Settings, name: &str, run: &Run) {
    if let Some(text) = check::stopped_early(settings, name, run) {
        eprintln!("{text}");
    }
}
