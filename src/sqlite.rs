use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result};

use crate::checkout;

/// A copy of the project's SQLite file, which itself is only read. Every version gets a copy of this
/// one, in a folder of its own.
pub struct File {
    /// As in the settings, relative to the folder of the app.
    path: PathBuf,
    original: PathBuf,
    copies: PathBuf,
    /// How many copies there were so far.
    count: AtomicUsize,
}

/// The copy for one run of a version. It's deleted with this.
pub struct Copy {
    pub path: PathBuf,
    /// The files that the app would open without it.
    pub originals: [PathBuf; 2],
}

impl File {
    pub fn open(path: &Path, project: &Path) -> Result<Self> {
        let file = Self {
            path: path.into(),
            original: project.join(path),
            copies: checkout::data_folder(project)?.join("sqlite"),
            count: AtomicUsize::new(0),
        };
        // An interrupted run leaves its copies behind.
        file.delete_copies();
        copy(&file.original, &file.copy_for("data"))?;
        Ok(file)
    }

    /// Makes a copy for the version that runs in `folder`. Windows can keep the last one open for a
    /// moment after its app was stopped, so each has its own folder.
    pub fn copy(&self, version: &str, folder: &Path) -> Result<Copy> {
        let number = self.count.fetch_add(1, Ordering::Relaxed);
        let path = self.copy_for(&format!("{version}{number}"));
        copy(&self.copy_for("data"), &path)?;
        let replaced = folder.join(&self.path);
        // It often isn't in Git, and the app can keep other files there too.
        fs::create_dir_all(replaced.parent().unwrap())?;
        Ok(Copy {
            path,
            originals: [self.original.clone(), replaced],
        })
    }

    fn copy_for(&self, version: &str) -> PathBuf {
        self.copies.join(version).join("copy.sqlite3")
    }

    fn delete_copies(&self) {
        let _ = fs::remove_dir_all(&self.copies);
    }
}

impl Drop for Copy {
    fn drop(&mut self) {
        // If it's still open, it goes with the others at the end.
        let _ = fs::remove_dir_all(self.path.parent().unwrap());
    }
}

impl Drop for File {
    fn drop(&mut self) {
        self.delete_copies();
    }
}

fn copy(from: &Path, to: &Path) -> Result<()> {
    let folder = to.parent().unwrap();
    fs::create_dir_all(folder)?;
    fs::copy(from, to).with_context(|| format!("can't copy {}", from.display()))?;
    // What isn't in the file itself yet, while something has it open.
    for end in ["-wal", "-journal"] {
        let with_end = |path: &Path| {
            let mut path = path.as_os_str().to_owned();
            path.push(end);
            PathBuf::from(path)
        };
        if with_end(from).exists() {
            fs::copy(with_end(from), with_end(to))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_run_does_not_need_the_folder_of_the_first() {
        let folder = std::env::temp_dir().join("backend-checker-own-copies");
        fs::create_dir_all(folder.join("data")).unwrap();
        fs::write(folder.join("data/copy.sqlite3"), "notes").unwrap();
        let file = File {
            path: "latest/app.db".into(),
            original: folder.join("app.db"),
            copies: folder.clone(),
            count: AtomicUsize::new(0),
        };
        let copy = || file.copy("new", &folder.join("version")).unwrap();
        let (first, second) = (copy(), copy());
        let path = first.path.clone();
        drop(first);
        assert!(!path.exists());
        assert!(second.path.exists());
        assert!(folder.join("version/latest").exists());
    }
}
