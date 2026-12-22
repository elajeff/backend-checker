use std::fs;
use std::path::{Path, PathBuf, absolute};
use std::process::Command;

use anyhow::{Context, Result, bail};

/// Checks out `commit` and returns the folder that matches `project` in it.
///
/// The copy stays in `.git/backend-checker` between runs, so build output there can be reused.
/// It's a shared clone and not a worktree, which would show up in `git worktree list`.
pub fn check_out(project: &Path, commit: &str, share: &[PathBuf]) -> Result<PathBuf> {
    let commit = git(
        project,
        &["rev-parse", "--verify", &format!("{commit}^{{commit}}")],
    )?;
    let root = git(project, &["rev-parse", "--show-toplevel"])?;
    let subfolder = git(project, &["rev-parse", "--show-prefix"])?;
    let git_folder = git(project, &["rev-parse", "--absolute-git-dir"])?;

    let copy = Path::new(&git_folder).join("backend-checker").join("old");
    let copy_text = copy.to_str().context("the project path isn't valid text")?;
    if !copy.exists() {
        git(
            project,
            &[
                "clone",
                "--quiet",
                "--shared",
                "--no-checkout",
                &root,
                copy_text,
            ],
        )?;
    }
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

fn git(folder: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(folder)
        // Set inside Git hooks, where they'd point the copy's checkout at the project's own index.
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .context("can't run git")?;
    if !output.status.success() {
        bail!(
            "git {}: {}",
            args[0],
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_string())
}
