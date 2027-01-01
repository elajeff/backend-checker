use std::collections::BTreeMap;
use std::fs::{self, File};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf, absolute};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use crate::app::RunningApp;
use crate::cause::Blob;
use crate::settings::App;

/// One for each version of a check, and two to undo parts of the edit in. The next check often needs
/// one of them again, so none belongs to the old or the new version. They aren't renamed, since
/// build output can contain its own path.
const COPIES: [&str; 4] = ["a", "b", "c", "d"];

/// In the copy's Git folder: what's checked out, the folder it's a copy of, and what was built last.
const VERSION: &str = "backend-checker-version";
const PROJECT: &str = "backend-checker-project";
const BUILT: &str = "backend-checker-built";

/// Checks out `commit` and returns the folder that matches `project` in it. `in_use` are the folders
/// of the other versions.
///
/// The copy stays in `.git/backend-checker` between runs, so build output there can be reused.
/// It's a repository that reads the project's objects and not a worktree, which would show up in
/// `git worktree list`.
pub fn check_out(
    project: &Path,
    commit: &str,
    share: &[PathBuf],
    in_use: &[&Path],
) -> Result<PathBuf> {
    let commit = git(
        project,
        &["rev-parse", "--verify", &format!("{commit}^{{commit}}")],
    )?;
    let subfolder = git(project, &["rev-parse", "--show-prefix"])?;
    let tree = git(project, &["rev-parse", &format!("{commit}^{{tree}}")])?;
    let data = data_folder(project)?;
    let mut copies: Vec<_> = COPIES.iter().map(|name| data.join(name)).collect();
    copies.retain(|copy| !in_use.iter().any(|folder| folder.starts_with(copy)));
    let has_tree = |copy: &&PathBuf| {
        let version = fs::read_to_string(copy.join(".git").join(VERSION));
        version.is_ok_and(|version| version == tree)
    };
    let copy = copies.iter().find(has_tree).unwrap_or(&copies[0]).clone();
    // `clone --shared` sets this too, but copies the objects instead if the project is a shallow
    // clone, and then later commits are missing.
    let args = [
        "rev-parse",
        "--path-format=absolute",
        "--git-path",
        "objects",
    ];
    let objects = git(project, &args)?;
    if fill(project, &copy, &objects, &commit).is_err() {
        // Such as after a cleanup tool has deleted the empty folders in it.
        if copy.exists() {
            fs::remove_dir_all(&copy)
                .with_context(|| format!("can't delete {}", copy.display()))?;
        }
        fill(project, &copy, &objects, &commit)?;
    }

    let folder = copy.join(subfolder);
    for path in share {
        share_path(&project.join(path), &folder.join(path))?;
    }
    let root = git(project, &["rev-parse", "--show-toplevel"])?;
    fs::write(copy.join(".git").join(PROJECT), root)?;
    fs::write(copy.join(".git").join(VERSION), tree)?;
    Ok(folder)
}

fn fill(project: &Path, copy: &Path, objects: &str, commit: &str) -> Result<()> {
    let wanted = line_endings(project);
    if copy.exists() && line_endings(copy) != wanted {
        // Git leaves files alone that didn't change between two commits.
        fs::remove_dir_all(copy)?;
    }
    if !copy.exists() {
        fs::create_dir(copy)?;
        git(copy, &["init", "--quiet"])?;
        for (name, value) in &wanted {
            git(copy, &["config", name, value])?;
        }
    }
    let alternates = copy.join(".git/objects/info/alternates");
    fs::write(alternates, format!("{objects}\n"))?;
    let checkout = ["checkout", "--quiet", "--force", "--detach", commit];
    git(copy, &checkout)?;
    Ok(())
}

/// The project can have other settings for them than the ones for all projects, which the copy gets
/// too.
fn line_endings(folder: &Path) -> BTreeMap<String, String> {
    let settings = git(
        folder,
        &["config", "--get-regexp", r"^core\.(autocrlf|eol)$"],
    );
    // The last one counts, and without any it's an error.
    let settings = settings.unwrap_or_default();
    let settings = settings.lines().filter_map(|line| line.split_once(' '));
    settings
        .map(|(name, value)| (name.into(), value.into()))
        .collect()
}

/// Builds the version in `folder`, unless it's a copy from `check_out` that's already built.
pub fn build(app: &App, folder: &Path) -> Result<()> {
    if app.build.is_none() {
        return Ok(());
    }
    let git_folder = PathBuf::from(git(folder, &["rev-parse", "--absolute-git-dir"])?);
    let Ok(version) = fs::read_to_string(git_folder.join(VERSION)) else {
        return RunningApp::build(app, folder, None);
    };
    let mut shared = DefaultHasher::new();
    for path in &app.share {
        add_files(&folder.join(path), &mut shared)?;
    }
    let built = git_folder.join(BUILT);
    let wanted = format!(
        "{version}\n{}\n{:?}\n{:?}\n{}",
        folder.display(),
        app.build,
        app.build_env().collect::<Vec<_>>(),
        shared.finish()
    );
    if fs::read_to_string(&built).is_ok_and(|text| text == wanted) {
        return Ok(());
    }
    // A build that fails can leave the files of two versions behind.
    if built.exists() {
        fs::remove_file(&built)?;
    }
    RunningApp::build(app, folder, root_of_links(app, folder)?.as_deref())?;
    // The next checkout undoes what a build does to files that are in Git.
    if git(folder, &["status", "--porcelain", "--untracked-files=no"])?.is_empty() {
        fs::write(&built, wanted)?;
    }
    Ok(())
}

/// The closest folder that contains the copy and everything it links to.
fn root_of_links(app: &App, copy: &Path) -> Result<Option<PathBuf>> {
    let copy = copy.canonicalize()?;
    let mut root = copy.as_path();
    for path in &app.share {
        let target = copy.join(path).canonicalize()?;
        while !target.starts_with(root) {
            // On another drive.
            let Some(parent) = root.parent() else {
                return Ok(None);
            };
            root = parent;
        }
    }
    Ok((root != copy).then(|| {
        let root = root.display().to_string();
        // Windows puts this in front, and most programs can't read it.
        root.trim_start_matches(r"\\?\").into()
    }))
}

/// Adds what tells if something in `path` has changed. Reading every file of a `node_modules` would
/// take longer than most builds, so in folders it's the time and the size.
fn add_files(path: &Path, hash: &mut DefaultHasher) -> Result<()> {
    if path.is_file() {
        fs::read(path)?.hash(hash);
        return Ok(());
    }
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let data = entry.metadata()?;
        entry.file_name().hash(hash);
        if data.is_dir() {
            add_files(&entry.path(), hash)?;
        } else {
            (data.modified()?, data.len()).hash(hash);
        }
    }
    Ok(())
}

/// Commits the current files, without the ignored ones and without touching the branch or the
/// index, and returns the commit.
pub fn snapshot(project: &Path) -> Result<String> {
    let root = git(project, &["rev-parse", "--show-toplevel"])?;
    let root = Path::new(&root);
    let data = data_folder(project)?;
    // Git leaves this behind if it's stopped halfway. No other check can be using it, see `lock`.
    let _ = fs::remove_file(data.join("index.lock"));
    let index = data.join("index");
    let index = index
        .to_str()
        .context("the project path isn't valid text")?;
    let git = |args: &[&str]| run_git(root, args, &[("GIT_INDEX_FILE", index)]);
    // Files can be in Git and in .gitignore, and `add` alone would leave them out.
    git(&["read-tree", "HEAD"])?;
    git(&["add", "--all"])?;
    let tree = git(&["write-tree"])?;
    commit_tree(&tree, root)
}

fn commit_tree(tree: &str, project: &Path) -> Result<String> {
    // Git refuses to commit without a name.
    let user = ["-c", "user.name=backend-checker", "-c", "user.email="];
    let commit = ["commit-tree", tree, "-p", "HEAD", "-m", "backend-checker"];
    git(project, &[&user[..], &commit[..]].concat())
}

pub fn read_blob(project: &Path, id: &str) -> Result<Vec<u8>> {
    output(project, &["cat-file", "blob", id], &[], &[])
}

pub fn write_blob(project: &Path, text: &[u8]) -> Result<String> {
    let id = output(project, &["hash-object", "-w", "--stdin"], &[], text)?;
    Ok(String::from_utf8(id)?.trim().into())
}

/// Commits `commit` with other content in some files, and returns the new commit.
pub fn commit_with(project: &Path, commit: &str, files: &[(&str, Blob)]) -> Result<String> {
    let index = data_folder(project)?.join("index-cause");
    let index = index
        .to_str()
        .context("the project path isn't valid text")?;
    let git = |args: &[&str]| run_git(project, args, &[("GIT_INDEX_FILE", index)]);
    git(&["read-tree", commit])?;
    // One line for each, and no mode means that the file is gone.
    let nothing = "0".repeat(40);
    let lines = files.iter().map(|(file, blob)| match blob {
        Some((mode, id)) => format!("{mode} {id}\t{file}\n"),
        None => format!("0 {nothing}\t{file}\n"),
    });
    let lines: String = lines.collect();
    let env = [("GIT_INDEX_FILE", index)];
    output(
        project,
        &["update-index", "--index-info"],
        &env,
        lines.as_bytes(),
    )?;
    commit_tree(&git(&["write-tree"])?, project)
}

/// How an app that runs in `folder` can write the path of its checkout, and of the project it's a
/// copy of. Linked folders such as `node_modules` are still in the project.
pub fn own_folders(folder: &Path) -> Result<Vec<String>> {
    let root = git(folder, &["rev-parse", "--show-toplevel"])?;
    let mut folders = vec![root.clone()];
    folders.extend(fs::read_to_string(
        Path::new(&root).join(".git").join(PROJECT),
    ));
    let spellings = |folder: String| {
        let windows = folder.replace('/', "\\");
        let in_json = windows.replace('\\', "\\\\");
        let in_url = folder.replace(' ', "%20");
        [in_json, windows, folder, in_url]
    };
    Ok(folders.into_iter().flat_map(spellings).collect())
}

/// Where this project's checkouts are kept.
pub fn data_folder(project: &Path) -> Result<PathBuf> {
    let git_folder = git(project, &["rev-parse", "--absolute-git-dir"])?;
    let folder = Path::new(&git_folder).join("backend-checker");
    fs::create_dir_all(&folder)?;
    Ok(folder)
}

/// Where the answers of other services are kept. `folder` can be a checkout of the project.
pub fn answers_folder(folder: &Path) -> Result<PathBuf> {
    let git_folder = PathBuf::from(git(folder, &["rev-parse", "--absolute-git-dir"])?);
    let project = fs::read_to_string(git_folder.join(PROJECT));
    let project = project.map_or(folder.to_path_buf(), PathBuf::from);
    Ok(data_folder(&project)?.join("answers"))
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
    // The folder around it can be missing from Git too.
    if let Some(folder) = to.parent() {
        fs::create_dir_all(folder)?;
    }
    if from.is_file() {
        fs::copy(from, to).with_context(|| format!("can't copy {}", from.display()))?;
    } else if !from.is_dir() {
        bail!("{} is in `share` but doesn't exist", from.display());
    }
    // It still points to the old place if the project was moved.
    if to.is_symlink() && to.canonicalize().ok() != from.canonicalize().ok() {
        remove_link(to)?;
    }
    if from.is_dir() && !to.exists() {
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

#[cfg(windows)]
fn remove_link(link: &Path) -> Result<()> {
    Ok(fs::remove_dir(link)?)
}

#[cfg(unix)]
fn link_folder(from: &Path, to: &Path) -> Result<()> {
    Ok(std::os::unix::fs::symlink(from, to)?)
}

#[cfg(unix)]
fn remove_link(link: &Path) -> Result<()> {
    Ok(fs::remove_file(link)?)
}

pub fn git(folder: &Path, args: &[&str]) -> Result<String> {
    run_git(folder, args, &[])
}

fn run_git(folder: &Path, args: &[&str], env: &[(&str, &str)]) -> Result<String> {
    // Source files aren't always UTF-8, and a diff has their text.
    let text = output(folder, args, env, &[])?;
    Ok(String::from_utf8_lossy(&text).trim().to_string())
}

fn output(folder: &Path, args: &[&str], env: &[(&str, &str)], input: &[u8]) -> Result<Vec<u8>> {
    let mut git = Command::new("git")
        // Names with letters such as `é` would come with quotes and numbers.
        .args(["-c", "core.quotePath=false"])
        .args(args)
        .current_dir(folder)
        // Set inside Git hooks, where they'd point the copy's checkout at the project's own index.
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .envs(env.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("can't run git")?;
    // Dropped after this, or Git would wait for more.
    git.stdin.take().unwrap().write_all(input)?;
    let output = git.wait_with_output()?;
    if !output.status.success() {
        bail!(
            "git {}: {}",
            args[0],
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output.stdout)
}
