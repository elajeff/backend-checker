use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;

use anyhow::Result;

use crate::checkout::git;

/// Endings of files with code that a backend can run.
const CODE: [&str; 20] = [
    "cjs", "cs", "cts", "ex", "exs", "go", "java", "js", "jsx", "kt", "mjs", "mts", "php", "py",
    "rb", "rs", "scala", "sql", "ts", "tsx",
];

/// The languages where it can tell which lines ran.
pub const FOLLOWED: &str =
    "Java, in Python 3.12 or newer, and in Node if the build has source maps and isn't minified";

/// Line numbers and their text, by file. The paths are relative to the app's folder.
pub type Lines = BTreeMap<String, BTreeMap<u32, String>>;

/// What was edited between two versions.
#[derive(Default)]
pub struct Edits {
    /// Lines that were only removed. Next to a new line, the new one stands for the edit.
    pub removed: Lines,
    pub new: Lines,
}

/// What an app did with the edited lines of its version.
#[derive(Clone, Default)]
pub struct Followed {
    /// Endings of the languages where it would know about every file that's loaded. In Node a build
    /// can leave out where its code came from.
    pub started: HashSet<&'static str>,
    pub loaded: HashSet<String>,
    /// Lines that can run. Comments and the like can't.
    pub code: HashSet<(String, u32)>,
    pub ran: HashSet<(String, u32)>,
    /// Lines with more than one statement or call, where only some of them ran.
    pub ran_partly: HashSet<(String, u32)>,
}

impl Edits {
    pub fn between(project: &Path, old: &str, new: &str, watch: &[String]) -> Result<Self> {
        let mut args = vec![
            "-c",
            "core.quotePath=false",
            "diff",
            "--unified=0",
            "--relative",
            "--no-prefix",
            "--no-color",
            "--no-ext-diff",
            // Editors change line endings.
            "--ignore-space-at-eol",
            old,
            new,
            "--",
        ];
        args.extend(watch.iter().map(String::as_str));
        Ok(Self::parse(&git(project, &args)?))
    }

    fn parse(diff: &str) -> Self {
        let mut edits = Self::default();
        let (mut old_file, mut new_file) = ("", "");
        let mut lines = diff.lines();
        while let Some(line) = lines.next() {
            if let Some(file) = line.strip_prefix("--- ") {
                old_file = file.trim_end_matches('\t');
            } else if let Some(file) = line.strip_prefix("+++ ") {
                new_file = file.trim_end_matches('\t');
            } else if let Some((old, new)) = hunk(line) {
                let mut take = |(start, count): (u32, u32)| -> BTreeMap<u32, String> {
                    let texts = lines.by_ref().filter(|line| !line.starts_with('\\'));
                    let texts = texts.take(count as usize);
                    let texts = texts.map(|line| line[1..].trim().to_string());
                    (start..).zip(texts).collect()
                };
                let (removed, added) = (take(old), take(new));
                let (side, file, edited) = match added.is_empty() {
                    true => (&mut edits.removed, old_file, removed),
                    false => (&mut edits.new, new_file, added),
                };
                if is_code(file) && !is_test(file) {
                    side.entry(file.into()).or_default().extend(edited);
                }
            }
        }
        edits
    }
}

/// The start and length of both sides in `@@ -12,3 +14 @@`.
pub fn hunk(line: &str) -> Option<((u32, u32), (u32, u32))> {
    let (old, rest) = line.strip_prefix("@@ -")?.split_once(" +")?;
    let (new, _) = rest.split_once(" @@")?;
    let range = |text: &str| {
        let (start, count) = text.split_once(',').unwrap_or((text, "1"));
        Some((start.parse().ok()?, count.parse().ok()?))
    };
    Some((range(old)?, range(new)?))
}

pub fn ending(file: &str) -> &str {
    file.rsplit_once('.').unwrap_or_default().1
}

fn is_code(file: &str) -> bool {
    // MyBatis reads its SQL from there. In a Java project's own folder it's `pom.xml` and the like.
    let has_sql = ending(file) == "xml" && format!("/{file}").contains("/src/main/");
    has_sql || CODE.contains(&ending(file))
}

/// Whether the app can work differently after an edit to this file.
pub fn can_matter(file: &str) -> bool {
    !is_test(file) && !file.ends_with("backend-checker.toml") && !file.ends_with(".md")
}

pub fn is_test(file: &str) -> bool {
    let (folders, name) = file.rsplit_once('/').unwrap_or(("", file));
    folders
        .split('/')
        .any(|name| ["test", "tests", "__tests__", "spec"].contains(&name))
        || name.starts_with("test_")
        || ["_test.", ".test.", ".spec."]
            .iter()
            .any(|part| name.contains(part))
        || name == "conftest.py"
}

/// The edited files in a language that wasn't followed, so nobody knows if their lines ran.
pub fn not_followed(edits: &Edits, old: &Followed, new: &Followed) -> Vec<String> {
    let files = [(&edits.new, new), (&edits.removed, old)]
        .into_iter()
        .flat_map(|(lines, followed)| {
            let files = lines.keys();
            files.filter(|file| {
                !followed.loaded.contains(*file) && !followed.started.contains(ending(file))
            })
        });
    // A file can have both new and removed lines.
    let files: BTreeSet<_> = files.cloned().collect();
    files.into_iter().collect()
}

/// The edited lines that didn't run in either version, with neighbours in one entry.
pub fn not_run(edits: &Edits, old: &Followed, new: &Followed) -> Vec<String> {
    let mut found = Vec::new();
    for (lines, followed, note) in [(&edits.new, new, ""), (&edits.removed, old, " (removed)")] {
        for (file, lines) in lines {
            if !followed.loaded.contains(file) {
                // Otherwise it's in `not_followed`.
                if followed.started.contains(ending(file)) {
                    found.push(format!("{file}{note}: the app never loads this file"));
                }
                continue;
            }
            // Start, end and text of the lines since the last one that ran.
            let mut open: Option<(u32, u32, &str)> = None;
            let mut previous = 0;
            let mut close = |part: Option<(u32, u32, &str)>| {
                if let Some((start, end, text)) = part {
                    let end = match start == end {
                        true if followed.ran_partly.contains(&(file.clone(), start)) => {
                            " (part of it)".into()
                        }
                        true => String::new(),
                        false => format!("-{end}"),
                    };
                    found.push(format!("{file}:{start}{end}{note}: {text}"));
                }
            };
            for (&line, text) in lines {
                let place = (file.clone(), line);
                if followed.ran.contains(&place) || line != previous + 1 {
                    close(open.take());
                }
                if followed.code.contains(&place) && !followed.ran.contains(&place) {
                    let start =
                        open.map_or((line, text.as_str()), |(start, _, text)| (start, text));
                    open = Some((start.0, line, start.1));
                }
                previous = line;
            }
            close(open);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_edited_lines_that_did_not_run() {
        let edits = Edits::parse(
            "\
diff --git app/notes.py app/notes.py
--- app/notes.py
+++ app/notes.py
@@ -3 +3,5 @@ def find(id):
-    return notes[id]
+    if id is None:
+        # Not saved yet
+        log(id)
+        return None
+    return notes.get(id)
@@ -20,2 +23,0 @@ def delete(id):
-    check_owner(id)
---count
diff --git app/unused.py app/unused.py
--- /dev/null
+++ app/unused.py
@@ -0,0 +1 @@
+x = 1
\\ No newline at end of file
diff --git pom.xml pom.xml
--- pom.xml
+++ pom.xml
@@ -8 +8 @@
-<version>1</version>
+<version>2</version>
diff --git src/main/resources/NoteMapper.xml src/main/resources/NoteMapper.xml
--- src/main/resources/NoteMapper.xml
+++ src/main/resources/NoteMapper.xml
@@ -4 +4 @@
-order by id
+order by title
diff --git tests/test_notes.py tests/test_notes.py
--- tests/test_notes.py
+++ tests/test_notes.py
@@ -1 +1 @@
-x = 1
+x = 2",
        );
        let followed = |code: &[u32], ran: &[u32]| {
            let places = |lines: &[u32]| {
                let lines = lines.iter();
                lines.map(|line| ("app/notes.py".into(), *line)).collect()
            };
            Followed {
                started: ["py"].into(),
                loaded: ["app/notes.py".into()].into(),
                code: places(code),
                ran: places(ran),
                ran_partly: HashSet::new(),
            }
        };
        let (old, new) = (followed(&[20], &[]), followed(&[3, 5, 6, 7], &[3, 7]));
        assert_eq!(
            not_run(&edits, &old, &new),
            [
                "app/notes.py:5-6: log(id)",
                "app/unused.py: the app never loads this file",
                "app/notes.py:20 (removed): check_owner(id)",
            ]
        );
        let unknown = not_followed(&edits, &old, &new);
        assert_eq!(unknown, ["src/main/resources/NoteMapper.xml"]);
    }
}
