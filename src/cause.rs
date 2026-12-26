//! Finds the part of an edit that a change comes from, by undoing parts of it and running the
//! requests again. An edited line that ran isn't the cause yet, so nothing else counts.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::Hash;
use std::path::{Path, PathBuf};
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::checkout::{self, git};
use crate::compare::{self, Because, Changed, Slower};
use crate::database::Source;
use crate::edits::{self, Followed, Lines};
use crate::log::LATEST;
use crate::progress::{self, Progress};
use crate::run::{Run, Version};
use crate::settings::Settings;

/// Edited lines with no more unchanged ones than this between them are one part. Undoing half of a
/// rewritten expression mostly doesn't build.
const CLOSE: u32 = 2;

/// Each can take as long as the check itself.
const MOST_RUNS: usize = 16;
/// After this it doesn't start another one.
const LONGEST: Duration = Duration::from_secs(60);

/// A part of an edit that can be undone by itself.
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    /// From the top of the repository.
    file: String,
    lines: Vec<Hunk>,
}

/// Neighbouring lines that were replaced. The numbers start at 1.
#[derive(Clone, Debug, PartialEq)]
struct Hunk {
    old: (u32, u32),
    new: (u32, u32),
    removed: Vec<String>,
    added: Vec<String>,
}

/// A file as Git has it. None if the version doesn't have it.
pub type Blob = Option<(String, String)>;

/// An edit in parts.
pub struct Parts {
    parts: Vec<Part>,
    files: BTreeMap<String, [Blob; 2]>,
    /// Whether nothing but these parts was edited, so without them it's the old version.
    is_all: bool,
    new: String,
    /// The folder of the app, from the top of the repository.
    prefix: String,
}

/// Without these parts, the change was gone.
#[derive(Clone, Debug, PartialEq)]
struct Cause {
    parts: Vec<usize>,
    /// If not, it's at least one of them.
    is_narrow: bool,
}

/// Something that only the new version does.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum Symptom {
    /// The request and `Difference::what`.
    Change(usize, String),
    Slower(String),
    DoesNotRun,
}

/// What a search needs to run a version again.
pub struct Versions<'a> {
    pub settings: &'a Settings,
    pub database: Option<&'a Source>,
    pub project: &'a Path,
    pub folders: [&'a Path; 2],
}

/// The edits behind the changes, to print.
#[derive(Default)]
pub struct Causes {
    pub short: String,
    pub full: String,
}

impl Parts {
    pub fn between(project: &Path, old: &str, new: &str, watch: &[String]) -> Result<Self> {
        let prefix = git(project, &["rev-parse", "--show-prefix"])?;
        // Editors change line endings.
        let common = [
            "-c",
            "core.quotePath=false",
            "diff",
            "--no-renames",
            "--ignore-space-at-eol",
        ];
        let mut files = BTreeMap::new();
        let mut is_all = true;
        let watch: Vec<_> = watch.iter().map(String::as_str).collect();
        let raw = ["--raw", "--no-abbrev", old, new, "--"];
        for line in git(project, &[&common[..], &raw, &watch].concat())?.lines() {
            // `:100644 100644 <old id> <new id> M	src/app.js`
            let Some((about, file)) = line.split_once('\t') else {
                continue;
            };
            if !edits::can_matter(file) {
                is_all = false;
                continue;
            }
            let about: Vec<_> = about.trim_start_matches(':').split(' ').collect();
            let blob = |mode: &str, id: &str| {
                let is_there = !mode.chars().all(|digit| digit == '0');
                is_there.then(|| (mode.to_string(), id.to_string()))
            };
            let sides = [blob(about[0], about[2]), blob(about[1], about[3])];
            files.insert(file.to_string(), sides);
        }
        let all = git(project, &["diff", "--name-only", "--no-renames", old, new])?;
        is_all &= all.lines().count() == files.len();
        let text = [
            "--unified=0",
            "--no-prefix",
            "--no-color",
            "--no-ext-diff",
            old,
            new,
            "--",
        ];
        let diff = git(project, &[&common[..], &text, &watch].concat())?;
        let mut parts = Vec::new();
        for (file, hunks) in hunks(&diff) {
            if files.contains_key(&file) {
                parts.extend(in_parts(&file, hunks));
            }
        }
        // Such as an image, or a file that can run now.
        for file in files.keys() {
            if !parts.iter().any(|part| part.file == *file) {
                parts.push(Part {
                    file: file.clone(),
                    lines: Vec::new(),
                });
            }
        }
        Ok(Self {
            parts,
            files,
            is_all,
            new: new.into(),
            prefix,
        })
    }

    /// The parts a request ran, and the ones where that isn't known.
    fn that_ran(&self, old: &Followed, new: &Followed) -> Vec<usize> {
        let did_not_run = |part: &Part| {
            let file = part.file.strip_prefix(&self.prefix);
            let file = file.unwrap_or(&part.file).to_string();
            let mut lines = part.lines.iter();
            !part.lines.is_empty()
                && lines.all(|hunk| {
                    let (followed, (start, count)) = match hunk.new.1 {
                        0 => (old, hunk.old),
                        _ => (new, hunk.new),
                    };
                    let mut lines = start..start + count;
                    followed.loaded.contains(&file)
                        && !lines.any(|line| followed.ran.contains(&(file.clone(), line)))
                })
        };
        let parts = self.parts.iter().enumerate();
        let ran = parts.filter(|(_, part)| !did_not_run(part));
        ran.map(|(index, _)| index).collect()
    }

    /// Commits the new version without the parts in `undone`.
    fn without(&self, project: &Path, undone: &BTreeSet<usize>) -> Result<String> {
        let mut files = Vec::new();
        for (file, [old, new]) in &self.files {
            let parts = self.parts.iter().enumerate();
            let (gone, kept): (Vec<_>, Vec<_>) = parts
                .filter(|(_, part)| part.file == *file)
                .partition(|(index, _)| undone.contains(index));
            if gone.is_empty() {
                continue;
            }
            let blob = match (old, new) {
                (Some((_, old)), Some((mode, new))) if !kept.is_empty() => {
                    let hunks = gone.iter().flat_map(|(_, part)| &part.lines);
                    let old = checkout::read_blob(project, old)?;
                    let new = checkout::read_blob(project, new)?;
                    let mixed = put_back(&old, &new, hunks);
                    Some((mode.clone(), checkout::write_blob(project, &mixed)?))
                }
                _ => old.clone(),
            };
            files.push((file.as_str(), blob));
        }
        checkout::commit_with(project, &self.new, &files)
    }

    /// Such as `src/notes.js:42`.
    fn name(&self, part: &Part) -> String {
        let file = part.file.strip_prefix(&self.prefix).unwrap_or(&part.file);
        let (Some(first), Some(last)) = (part.lines.first(), part.lines.last()) else {
            return file.into();
        };
        // Lines that are only gone have no number in the new file, so it's the one after them.
        let start = match first.new {
            (line, 0) => line + 1,
            (line, _) => line,
        };
        let end = last.new.0 + last.new.1.saturating_sub(1);
        match end > start {
            true => format!("{file}:{start}-{end}"),
            false => format!("{file}:{start}"),
        }
    }

    /// Each part that caused something, with its lines before and after.
    fn text(&self, causes: &[Cause], full: bool) -> String {
        const MOST_LINES: usize = 6;
        let of = |is_narrow| -> BTreeSet<usize> {
            let causes = causes.iter().filter(|cause| cause.is_narrow == is_narrow);
            causes.flat_map(|cause| cause.parts.clone()).collect()
        };
        let mut text = String::new();
        let titles = [
            (true, "It doesn't happen without these edits:"),
            (
                false,
                "It's one or more of these. Undoing fewer of them didn't work, or finding out \
                 would've taken too long:",
            ),
        ];
        for (is_narrow, title) in titles {
            let parts = of(is_narrow);
            if parts.is_empty() {
                continue;
            }
            text += &format!("\n{title}\n");
            for part in parts.iter().map(|part| &self.parts[*part]) {
                text += &format!("  {}\n", self.name(part));
                let removed = part.lines.iter().flat_map(|hunk| &hunk.removed);
                let added = part.lines.iter().flat_map(|hunk| &hunk.added);
                let lines = removed.clone().chain(added.clone());
                let indent = |line: &String| line.len() - line.trim_start().len();
                let filled = lines.filter(|line| !line.is_empty());
                let indent = filled.map(indent).min().unwrap_or_default();
                for (sign, lines) in [('-', removed.collect::<Vec<_>>()), ('+', added.collect())] {
                    let shown = if full { lines.len() } else { MOST_LINES };
                    for line in lines.iter().take(shown) {
                        text += &format!(
                            "    {sign} {}\n",
                            compare::cut_at(line.get(indent..).unwrap_or_default(), 160)
                        );
                    }
                    if lines.len() > shown {
                        text += &format!("    {sign} and {} more lines\n", lines.len() - shown);
                    }
                }
            }
        }
        text
    }
}

/// The hunks of each file in a diff without context.
fn hunks(diff: &str) -> Vec<(String, Vec<Hunk>)> {
    let mut files = Vec::<(String, Vec<Hunk>)>::new();
    let mut old_file = "";
    let mut lines = diff.lines();
    while let Some(line) = lines.next() {
        if let Some(file) = line.strip_prefix("--- ") {
            old_file = file.trim_end_matches('\t');
        } else if let Some(file) = line.strip_prefix("+++ ") {
            let file = match file.trim_end_matches('\t') {
                "/dev/null" => old_file,
                file => file,
            };
            files.push((file.into(), Vec::new()));
        } else if let Some((old, new)) = edits::hunk(line) {
            let mut take = |count: u32| -> Vec<String> {
                let texts = lines.by_ref().filter(|line| !line.starts_with('\\'));
                let texts = texts.take(count as usize);
                texts.map(|line| line[1..].trim_end().to_string()).collect()
            };
            let (removed, added) = (take(old.1), take(new.1));
            if let Some((_, hunks)) = files.last_mut() {
                hunks.push(Hunk {
                    old,
                    new,
                    removed,
                    added,
                });
            }
        }
    }
    files
}

/// Puts the ones that are close together into one part.
fn in_parts(file: &str, hunks: Vec<Hunk>) -> Vec<Part> {
    let mut parts = Vec::<Part>::new();
    for hunk in hunks {
        let last = parts.last().and_then(|part| part.lines.last());
        // With no lines on that side, the number is the one before the gap.
        let end = last.map(|last| last.old.0 + last.old.1.max(1));
        let start = hunk.old.0 + u32::from(hunk.old.1 == 0);
        match parts.last_mut() {
            Some(part) if end.is_some_and(|end| start <= end + CLOSE) => part.lines.push(hunk),
            _ => parts.push(Part {
                file: file.into(),
                lines: vec![hunk],
            }),
        }
    }
    parts
}

/// The new text with the old lines at `undone`.
fn put_back<'a>(old: &[u8], new: &[u8], undone: impl Iterator<Item = &'a Hunk>) -> Vec<u8> {
    let [old, new] = [old, new].map(|text| -> Vec<&[u8]> {
        text.split_inclusive(|character| *character == b'\n')
            .collect()
    });
    // Where it starts and how many lines it has. Without any, the number is the line before.
    let range = |(start, count): (u32, u32)| {
        let start = if count == 0 { start } else { start - 1 } as usize;
        start..start + count as usize
    };
    let mut text = Vec::new();
    let mut next = 0;
    for hunk in undone {
        let (from, to) = (range(hunk.old), range(hunk.new));
        text.extend(new[next..to.start].concat());
        text.extend(old[from].concat());
        next = to.end;
    }
    text.extend(new[next..].concat());
    text
}

/// What's left of the changes without some parts. None if that version doesn't run.
type Left<T> = Option<HashSet<T>>;

/// Undoes parts and remembers what happened.
struct Search<T, F> {
    /// Gets versions to run at the same time.
    undo: F,
    /// The parts to look at first.
    suspects: Vec<usize>,
    parts: usize,
    tried: HashMap<BTreeSet<usize>, Left<T>>,
    started: Instant,
    /// Whether a run was needed that there was no time for.
    ran_out: bool,
}

impl<T: Clone + Hash + Eq, F: Fn(&[BTreeSet<usize>]) -> Vec<Left<T>>> Search<T, F> {
    fn new(undo: F, parts: &Parts, suspects: Vec<usize>) -> Self {
        let mut tried = HashMap::new();
        if parts.is_all {
            // That's the old version.
            tried.insert((0..parts.parts.len()).collect(), Some(HashSet::new()));
        }
        Self {
            undo,
            suspects,
            parts: parts.parts.len(),
            tried,
            started: Instant::now(),
            ran_out: false,
        }
    }

    fn run<const N: usize>(&mut self, versions: [&BTreeSet<usize>; N]) {
        let mut versions = versions.to_vec();
        versions.retain(|undone| !self.tried.contains_key(*undone));
        if versions.is_empty() {
            return;
        }
        if self.tried.len() > MOST_RUNS || self.started.elapsed() > LONGEST {
            self.ran_out = true;
            return;
        }
        let versions: Vec<_> = versions.into_iter().cloned().collect();
        let left = (self.undo)(&versions);
        self.tried.extend(versions.into_iter().zip(left));
    }

    fn is_gone(&mut self, change: &T, undone: &BTreeSet<usize>) -> bool {
        self.run([undone]);
        let left = self.tried.get(undone).and_then(Option::as_ref);
        left.is_some_and(|left| !left.contains(change))
    }

    /// The fewest parts it takes, by halves. `also` are undone too. The change is gone without `parts`
    /// and `also`. This is `dd` from https://www.st.cs.uni-saarland.de/publications/details/zeller-hildebrandt-2002/
    fn smallest(&mut self, change: &T, parts: &[usize], also: &BTreeSet<usize>) -> Vec<usize> {
        if parts.len() == 1 {
            return parts.to_vec();
        }
        let (first, second) = parts.split_at(parts.len() / 2);
        let with = |parts: &[usize]| also.iter().chain(parts).copied().collect();
        self.run([&with(first), &with(second)]);
        for half in [first, second] {
            if self.is_gone(change, &with(half)) {
                return self.smallest(change, half, also);
            }
        }
        if self.ran_out {
            return parts.to_vec();
        }
        // It takes some of both.
        let mut found = self.smallest(change, second, &with(first));
        found.extend(self.smallest(change, first, &with(&found)));
        found.sort();
        found
    }

    /// Whether the change was gone too when one part was undone because of another change.
    fn explains(&self, cause: &Cause, change: &T) -> bool {
        let undone = cause.parts.iter().copied().collect::<BTreeSet<_>>();
        let left = self.tried.get(&undone).and_then(Option::as_ref);
        cause.parts.len() == 1 && left.is_some_and(|left| !left.contains(change))
    }

    /// None if the change is still there without any part of the edit, or if it's only gone together
    /// with other parts.
    fn cause(&mut self, change: &T) -> Option<Cause> {
        self.ran_out = false;
        let mut parts = self.suspects.clone();
        if parts.is_empty() || !self.is_gone(change, &parts.iter().copied().collect()) {
            // Such as an annotation or a setting, which never run.
            parts = (0..self.parts).collect();
            // Nothing was edited if there are none.
            if parts.is_empty() || !self.is_gone(change, &parts.iter().copied().collect()) {
                return None;
            }
        }
        let parts = self.smallest(change, &parts, &BTreeSet::new());
        let mut parts: BTreeSet<_> = parts.into_iter().collect();
        if !self.is_gone(change, &parts) {
            return None;
        }
        // Some could be there only because another half didn't build without them.
        let mut is_known = !self.ran_out;
        if is_known && parts.len() > 1 {
            for part in parts.clone() {
                let without = &parts - &BTreeSet::from([part]);
                if !without.is_empty() && self.is_gone(change, &without) {
                    parts = without;
                } else if !matches!(self.tried.get(&without), Some(Some(_))) {
                    // It didn't run, so nothing says that it takes this part.
                    is_known = false;
                }
            }
        }
        Some(Cause {
            is_narrow: is_known || parts.len() == 1,
            parts: parts.into_iter().collect(),
        })
    }
}

impl Versions<'_> {
    /// Finds out which edits the changes come from and adds that to them. `old` are two runs of the
    /// old version.
    pub fn find_causes(
        &self,
        parts: &Parts,
        old: [&Run; 2],
        new: &Run,
        changed: &mut [Changed],
        slower: &[Slower],
    ) -> Causes {
        let total = self.settings.sent().count();
        // What comes after the last request takes longer to see.
        let is_late = changed.iter().any(|request| request.index == total);
        // The requests after the last change don't matter.
        let last = changed.iter().map(|request| request.index + 1).max();
        let needed = match slower.is_empty() {
            true => last.unwrap_or_default().min(total),
            false => total,
        };
        let run = |folder: &Path, name| {
            let mut version =
                Version::start(self.settings, self.database, folder, name, &Lines::new())?;
            version.most_requests = needed;
            version.send_requests()?;
            if is_late {
                sleep(LATEST);
            }
            version.stop()
        };
        let undo = |undone: &[BTreeSet<usize>]| {
            let runs = self.run_without(parts, undone, run);
            let left = runs.into_iter().map(|new| {
                // If it hung, the changes after that aren't gone.
                let new = new.filter(|new| new.answers.len() == needed)?;
                let changed = compare::changed(self.settings, old, old, [&new; 2]);
                let slower = compare::slower(self.settings, &old, &[&new]);
                Some(symptoms(&changed, &slower).into_iter().collect())
            });
            left.collect()
        };
        let ran = parts.that_ran(&old[0].followed, &new.followed);
        let mut search = Search::new(undo, parts, ran);
        let mut found = Vec::new();
        // The ones with something missing only fail because an earlier request did.
        let (later, first): (Vec<_>, Vec<_>) = changed
            .iter_mut()
            .partition(|request| !request.missing.is_empty());
        for request in first.into_iter().chain(later) {
            let mut because = Because::default();
            let mut of = BTreeSet::new();
            for symptom in symptoms(std::slice::from_ref(request), &[]) {
                let known = found.iter().find(|cause| search.explains(cause, &symptom));
                let cause = match known {
                    Some(cause) => Some(Cause::clone(cause)),
                    None if request.missing.is_empty() => search.cause(&symptom),
                    None => None,
                };
                if let Some(cause) = cause {
                    of.extend(cause.parts.iter().copied());
                    because.is_wide |= !cause.is_narrow;
                    found.push(cause);
                } else {
                    because.is_partly = true;
                }
            }
            because.edits = of
                .iter()
                .map(|part| parts.name(&parts.parts[*part]))
                .collect();
            if !because.edits.is_empty() || request.missing.is_empty() {
                request.because = Some(because);
            }
        }
        for symptom in symptoms(&[], slower) {
            found.extend(search.cause(&symptom));
        }
        let [short, full] = [false, true].map(|full| parts.text(&found, full));
        Causes { short, full }
    }

    /// The edits without which the new version runs, if there are any.
    pub fn find_what_broke_it(&self, parts: &Parts) -> Option<String> {
        let start = |folder: &Path, name| {
            Version::start(self.settings, self.database, folder, name, &Lines::new()).map(drop)
        };
        let undo = |undone: &[BTreeSet<usize>]| {
            let started = self.run_without(parts, undone, start).into_iter();
            started.map(|run| run.map(|()| HashSet::new())).collect()
        };
        let mut search = Search::new(undo, parts, Vec::new());
        let cause = search.cause(&Symptom::DoesNotRun)?;
        Some(parts.text(&[cause], false))
    }

    /// Runs up to two versions without some parts. None if one doesn't build or start.
    fn run_without<T: Send>(
        &self,
        parts: &Parts,
        undone: &[BTreeSet<usize>],
        run: impl Fn(&Path, &'static str) -> Result<T> + Sync,
    ) -> Vec<Option<T>> {
        let _progress = Progress::new("looking for the cause, ");
        let app = &self.settings.app;
        let mut in_use: Vec<PathBuf> = self.folders.iter().map(|folder| folder.into()).collect();
        let mut folders = Vec::new();
        for undone in undone {
            let folder = parts.without(self.project, undone).and_then(|commit| {
                let in_use: Vec<_> = in_use.iter().map(PathBuf::as_path).collect();
                checkout::check_out(self.project, &commit, &app.share, &in_use)
            });
            in_use.extend(folder.as_ref().ok().cloned());
            folders.push(folder);
        }
        let run = |folder: Result<PathBuf>, name| {
            let folder = folder?;
            progress::show(name, "without some of the edits");
            checkout::build(app, &folder)?;
            run(&folder, name)
        };
        thread::scope(|scope| {
            let run = &run;
            let runs = folders.into_iter().zip(["old", "new"]);
            let runs: Vec<_> = runs
                .map(|(folder, name)| scope.spawn(move || run(folder, name)))
                .collect();
            let runs = runs.into_iter().map(|run| run.join().unwrap().ok());
            runs.collect()
        })
    }
}

fn symptoms(changed: &[Changed], slower: &[Slower]) -> Vec<Symptom> {
    let changes = changed.iter().flat_map(|request| {
        let changes = request.changes.iter();
        changes.map(|change| Symptom::Change(request.index, change.what.clone()))
    });
    let slower = slower
        .iter()
        .map(|slower| Symptom::Slower(slower.request.clone()));
    changes.chain(slower).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Eight parts, and `left` says what's left without some of them.
    fn cause(left: fn(&BTreeSet<usize>) -> Left<char>) -> (Option<Cause>, usize) {
        let mut search = Search {
            undo: |versions: &[BTreeSet<usize>]| versions.iter().map(left).collect(),
            suspects: Vec::new(),
            parts: 8,
            tried: HashMap::from([((0..8).collect(), Some(HashSet::new()))]),
            started: Instant::now(),
            ran_out: false,
        };
        (search.cause(&'x'), search.tried.len() - 1)
    }

    fn found(parts: &[usize]) -> Option<Cause> {
        Some(Cause {
            parts: parts.to_vec(),
            is_narrow: true,
        })
    }

    #[test]
    fn finds_nothing_without_an_edit() {
        let mut search = Search {
            undo: |_: &[BTreeSet<usize>]| Vec::new(),
            suspects: Vec::new(),
            parts: 0,
            tried: HashMap::from([(BTreeSet::new(), Some(HashSet::new()))]),
            started: Instant::now(),
            ran_out: false,
        };
        assert_eq!(search.cause(&'x'), None);
    }

    #[test]
    fn finds_the_part_that_makes_the_difference() {
        let (one, runs) = cause(|undone| match undone.contains(&2) {
            true => Some([].into()),
            false => Some(['x'].into()),
        });
        assert_eq!((one, runs), (found(&[2]), 6));
        // Each of them alone is enough for it to happen.
        let (two, _) = cause(|undone| match undone.contains(&2) && undone.contains(&5) {
            true => Some([].into()),
            false => Some(['x'].into()),
        });
        assert_eq!(two, found(&[2, 5]));
        // The last part doesn't build without the first one.
        let (needed, _) = cause(|undone| {
            let builds = !undone.contains(&0) || undone.contains(&7);
            let is_gone = undone.contains(&1);
            builds.then(|| if is_gone { [].into() } else { ['x'].into() })
        });
        assert_eq!(needed, found(&[1]));
        // Neither of the two runs without the other one.
        let (both, _) = cause(|undone| match (undone.contains(&2), undone.contains(&5)) {
            (true, true) => Some([].into()),
            (false, false) => Some(['x'].into()),
            _ => None,
        });
        let both = both.unwrap();
        assert_eq!((both.parts, both.is_narrow), (vec![2, 5], false));
        let (unknown, runs) = cause(|undone| (undone.len() == 8).then(HashSet::new));
        assert_eq!((unknown.unwrap().parts.len(), runs), (8, 14));
    }

    #[test]
    fn puts_lines_back() {
        let old = "a\nb\nc\nd\ne\nf\ng\nh\ni";
        let new = "a\nB\nBB\nc\nd\nf\ng\nh\nnew\ni";
        let diff = "\
--- src/a.js
+++ src/a.js
@@ -2 +2,2 @@
-b
+B
+BB
@@ -5 +5,0 @@
-e
@@ -8,0 +9 @@
+new
";
        let [(file, hunks)] = &hunks(diff)[..] else {
            panic!("another file");
        };
        assert_eq!(file, "src/a.js");
        let text = |undone: &[usize]| {
            let undone = undone.iter().map(|index| &hunks[*index]);
            String::from_utf8(put_back(old.as_bytes(), new.as_bytes(), undone)).unwrap()
        };
        assert_eq!(text(&[]), new);
        assert_eq!(text(&[0]), "a\nb\nc\nd\nf\ng\nh\nnew\ni");
        assert_eq!(text(&[1]), "a\nB\nBB\nc\nd\ne\nf\ng\nh\nnew\ni");
        assert_eq!(text(&[2]), "a\nB\nBB\nc\nd\nf\ng\nh\ni");
        assert_eq!(text(&[0, 1, 2]), old);
    }
}
