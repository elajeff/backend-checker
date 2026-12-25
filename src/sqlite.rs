use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::checkout;

/// A copy of the project's SQLite file, which itself is only read. Every version gets a copy of this
/// one, in a folder of its own.
pub struct File {
    /// As in the settings, relative to the folder of the app.
    path: PathBuf,
    original: PathBuf,
    copies: PathBuf,
}

/// The copy for one version.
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
        };
        // An interrupted run leaves its copies behind.
        file.delete_copies();
        copy(&file.original, &file.copy_for("data"))?;
        Ok(file)
    }

    /// Makes a copy for the version that runs in `folder`. If it ran before, that copy goes.
    pub fn copy(&self, version: &str, folder: &Path) -> Result<Copy> {
        let path = self.copy_for(version);
        copy(&self.copy_for("data"), &path)?;
        Ok(Copy {
            path,
            originals: [self.original.clone(), folder.join(&self.path)],
        })
    }

    fn copy_for(&self, version: &str) -> PathBuf {
        self.copies.join(version).join("copy.sqlite3")
    }

    fn delete_copies(&self) {
        let _ = fs::remove_dir_all(&self.copies);
    }
}

impl Drop for File {
    fn drop(&mut self) {
        self.delete_copies();
    }
}

fn copy(from: &Path, to: &Path) -> Result<()> {
    let folder = to.parent().unwrap();
    if folder.exists() {
        fs::remove_dir_all(folder).with_context(|| format!("can't delete {}", folder.display()))?;
    }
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
