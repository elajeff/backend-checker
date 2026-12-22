use std::fs::{self, File};
use std::path::{Path, PathBuf, absolute};
use std::process::Command;

use anyhow::{Context, Result, bail};

/// Checks out `commit` as the `old` or `new` version and returns the folder that matches `project` in it.
///
/// The copy stays in `.git/backend-checker` between runs, so build output there can be reused.
/// It's a repository that reads the project's objects and not a worktree, which would show up in
/// `git worktree list`.
pub fn check_out(
    project: &Path,
    commit: &str,
    share: &[PathBuf],
    version: &str,
) -> Result<PathBuf> {
    let commit = git(
        project,
        &["rev-parse", "--verify", &format!("{commit}^{{commit}}")],
    )?;
    let subfolder = git(project, &["rev-parse", "--show-prefix"])?;
    let copy = data_folder(project)?.join(version);
    if !copy.exists() {
        fs::create_dir(&copy)?;
        git(&copy, &["init", "--quiet"])?;
    }
    // `clone --shared` sets this too, but copies the objects instead if the project is a shallow
    // clone, and then later commits are missing.
    let args = [
        "rev-parse",
        "--path-format=absolute",
        "--git-path",
        "objects",
    ];
    let objects = git(project, &args)?;
    let alternates = copy.join(".git/objects/info/alternates");
    fs::write(alternates, objects + "\n")?;
    git(
        &copy,
        &["checkout", "--quiet", "--force", "--detach", &commit],
    )?;

    let folder = copy.join(subfolder);
    for path in share {
        share_path(&project.join(path), &folder.join(path))?;
    }
    Ok(folder)
}

/// Commits the current files, without the ignored ones and without touching the branch or the
/// index, and returns the commit.
pub fn snapshot(project: &Path) -> Result<String> {
    let root = git(project, &["rev-parse", "--show-toplevel"])?;
    let root = Path::new(&root);
    let data = data_folder(project)?;
    let index = data.join("index");
    let index = index
        .to_str()
        .context("the project path isn't valid text")?;
    let git = |args: &[&str]| run_git(root, args, &[("GIT_INDEX_FILE", index)]);
    // Files can be in Git and in .gitignore, and `add` alone would leave them out.
    git(&["read-tree", "HEAD"])?;
    git(&["add", "--all"])?;
    let tree = git(&["write-tree"])?;
    // Git refuses to commit without a name.
    let user = ["-c", "user.name=backend-checker", "-c", "user.email="];
    let commit = ["commit-tree", &tree, "-p", "HEAD", "-m", "backend-checker"];
    git(&[&user[..], &commit[..]].concat())
}

/// Where this project's checkouts are kept.
pub fn data_folder(project: &Path) -> Result<PathBuf> {
    let git_folder = git(project, &["rev-parse", "--absolute-git-dir"])?;
    let folder = Path::new(&git_folder).join("backend-checker");
    fs::create_dir_all(&folder)?;
    Ok(folder)
}

/// Two runs at the same time would use the same folders and database copies. The lock is gone
/// when the file is dropped.
pub fn lock(project: &Path) -> Result<File> {
    let file = File::create(data_folder(project)?.join("lock"))?;
    if file.try_lock().is_err() {
        eprintln!("Waiting for another backend-checker in this project.");
        file.lock()?;
    }
    Ok(file)
}

/// Files that aren't in Git, such as `node_modules` or `.env`, are missing from the copy.
fn share_path(from: &Path, to: &Path) -> Result<()> {
    if from.is_file() {
        fs::copy(from, to).with_context(|| format!("can't copy {}", from.display()))?;
    } else if !from.is_dir() {
        bail!("{} is in `share` but doesn't exist", from.display());
    } else if !to.exists() {
        link_folder(&absolute(from)?, &absolute(to)?)
            .with_context(|| format!("can't link {}", from.display()))?;
    }
    Ok(())
}

// Symbolic links need extra rights on Windows, junctions don't.
#[cfg(windows)]
fn link_folder(from: &Path, to: &Path) -> Result<()> {
    let command = format!("mklink /J \"{}\" \"{}\"", to.display(), from.display());
    let output = crate::app::shell(&command).output()?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(())
}

#[cfg(unix)]
fn link_folder(from: &Path, to: &Path) -> Result<()> {
    Ok(std::os::unix::fs::symlink(from, to)?)
}

pub fn git(folder: &Path, args: &[&str]) -> Result<String> {
    run_git(folder, args, &[])
}

fn run_git(folder: &Path, args: &[&str], env: &[(&str, &str)]) -> Result<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(folder)
        // Set inside Git hooks, where they'd point the copy's checkout at the project's own index.
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .envs(env.iter().copied())
        .output()
        .context("can't run git")?;
    if !output.status.success() {
        bail!(
            "git {}: {}",
            args[0],
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    // Source files aren't always UTF-8, and a diff has their text.
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}
