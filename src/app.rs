use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Child;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU16, AtomicU32, Ordering};
use std::sync::{LazyLock, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
#[cfg(unix)]
use process_wrap::std::ProcessGroup;
use process_wrap::std::{ChildWrapper, CommandWrap};
#[cfg(windows)]
use process_wrap::std::{JobObject, KillOnDrop};

use crate::settings::App;

/// pnpm 12 installs the packages again if a script runs in another folder than they were
/// installed in. `node_modules` is a link to the user's own, so theirs would lead into the copy.
const NO_INSTALL: [(&str, &str); 1] = [("pnpm_config_verify_deps_before_run", "false")];

/// A started backend. Dropping it stops the process and everything it started.
pub struct RunningApp {
    child: Box<dyn ChildWrapper>,
    #[cfg(unix)]
    watcher: Child,
    log: PathBuf,
    pub url: String,
}

impl RunningApp {
    /// `root` is a folder outside of `folder` that has everything the build needs.
    pub fn build(app: &App, folder: &Path, root: Option<&Path>) -> Result<()> {
        let Some(build) = &app.build else {
            return Ok(());
        };
        // Not a pipe, since a build can leave a daemon running that keeps it open.
        static BUILDS: AtomicU32 = AtomicU32::new(0);
        let count = BUILDS.fetch_add(1, Ordering::Relaxed);
        let name = format!("backend-checker-build-{}-{count}.log", std::process::id());
        let log = std::env::temp_dir().join(name);
        let output = File::create(&log)?;
        let mut command = shell(build);
        command
            .current_dir(folder)
            .envs(NO_INSTALL)
            // If `node_modules` is a link, Nx takes the old output from its cache after an edit.
            .env("NX_SKIP_NX_CACHE", "true")
            .envs(app.build_env())
            .stdin(Stdio::null())
            .stdout(output.try_clone()?)
            .stderr(output);
        if let Some(root) = root {
            // Next.js doesn't build with a linked `node_modules` outside of its root. This is how
            // hosts such as Vercel tell it, and the app's own settings go before it.
            command.env("NEXT_PRIVATE_OUTPUT_TRACE_ROOT", root);
        }
        let mut child = spawn(command.into()).with_context(|| format!("can't run {build}"))?;
        let status = child.wait()?;
        has_stopped(child.id());
        let text = fs::read(&log).unwrap_or_default();
        let _ = fs::remove_file(&log);
        if !status.success() {
            let text = String::from_utf8_lossy(&text);
            bail!("`{build}` failed\n{}", last_lines(&text));
        }
        Ok(())
    }

    /// `places` are the names to fill in, and `env` goes on top of the environment in the settings.
    pub fn start(
        app: &App,
        folder: &Path,
        places: &[(&str, String)],
        env: &BTreeMap<String, OsString>,
    ) -> Result<Self> {
        let port = free_port()?;
        let fill = |text: &str| {
            let text = text.replace("{port}", &port.to_string());
            let fill = |text: String, (name, value): &(&str, String)| text.replace(name, value);
            places.iter().fold(text, fill)
        };
        let log = std::env::temp_dir().join(format!("backend-checker-{port}.log"));
        let output = File::create(&log)?;
        let start = fill(&app.start);
        let mut command = shell(&start);
        command
            .current_dir(folder)
            .envs(NO_INSTALL)
            // Otherwise Python has the texts in a set in another order every time it starts.
            .env("PYTHONHASHSEED", "0")
            .envs(app.env.iter().map(|(name, value)| (name, fill(value))))
            .envs(env.iter().map(|(name, value)| {
                let filled = value.to_str().map(|value| fill(value).into());
                (name, filled.unwrap_or_else(|| value.clone()))
            }))
            .stdin(Stdio::null())
            .stdout(output.try_clone()?)
            .stderr(output);
        let mut command = CommandWrap::from(command);
        // Windows also ends everything in a job when the check itself is killed. A build isn't in
        // one, since it can leave a daemon running for the next build. `watch` does it elsewhere.
        #[cfg(windows)]
        command.wrap(JobObject).wrap(KillOnDrop);
        #[cfg(unix)]
        command.wrap(ProcessGroup::leader());
        let child = spawn(command).with_context(|| format!("can't run {start}"))?;
        let mut running = Self {
            #[cfg(unix)]
            watcher: watch(child.id())?,
            child,
            log,
            url: format!("http://127.0.0.1:{port}"),
        };
        running.wait_until_ready(app, port)?;
        Ok(running)
    }

    fn wait_until_ready(&mut self, app: &App, port: u16) -> Result<()> {
        let started = Instant::now();
        let mut listens = false;
        let path = app.ready_path();
        let url = format!("{}{path}", self.url);
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(5)))
            // `/` often leads to a frontend that isn't running.
            .max_redirects(if app.ready.is_some() { 10 } else { 0 })
            .build()
            .into();
        while started.elapsed() < Duration::from_secs(app.ready_seconds) {
            if let Some(status) = self.child.try_wait()? {
                bail!("the app stopped early ({status})\n{}", self.last_output());
            }
            if is_used(port) {
                listens = true;
                match agent.get(&url).call() {
                    Ok(_) => return Ok(()),
                    Err(ureq::Error::StatusCode(status)) if app.ready.is_none() && status < 500 => {
                        return Ok(());
                    }
                    Err(_) => {}
                }
            }
            sleep(Duration::from_millis(100));
        }
        if !listens {
            bail!(
                "the app didn't open the port it was given within {} seconds. It has to get \
                 {{port}}, in `start` or in the variable it reads its port from, such as `PORT` in \
                 `[app.env]`\n{}",
                app.ready_seconds,
                self.last_output()
            );
        }
        bail!(
            "{path} didn't answer within {} seconds\n{}",
            app.ready_seconds,
            self.last_output()
        );
    }

    fn last_output(&self) -> String {
        last_lines(&String::from_utf8_lossy(
            &fs::read(&self.log).unwrap_or_default(),
        ))
    }
}

impl Drop for RunningApp {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            let _ = self.watcher.kill();
            let _ = self.watcher.wait();
        }
        let _ = self.child.kill();
        has_stopped(self.child.id());
        let _ = fs::remove_file(&self.log);
    }
}

/// Ids of the builds and apps that are running.
static RUNNING: Mutex<Vec<u32>> = Mutex::new(Vec::new());

fn spawn(mut command: CommandWrap) -> io::Result<Box<dyn ChildWrapper>> {
    let mut running = RUNNING.lock().unwrap();
    let child = command.spawn()?;
    running.push(child.id());
    Ok(child)
}

fn has_stopped(id: u32) {
    RUNNING.lock().unwrap().retain(|other| *other != id);
}

/// On Linux and macOS a terminal only sends Ctrl+C to the process group in front, and `shell` puts
/// each app in one of its own.
pub fn stop_all_on_ctrl_c() -> Result<()> {
    let stop_all = || {
        // Nothing new can start while this is locked.
        let running = RUNNING.lock().unwrap();
        running.iter().for_each(|id| stop_tree(*id));
        // What shells use for a program that was stopped with Ctrl+C.
        std::process::exit(130);
    };
    ctrlc::set_handler(stop_all).context("can't listen for Ctrl+C")
}

/// The system gives ports above these to outgoing connections, and one of those could take the
/// port before the app does. So asking it for a free one isn't safe.
const FIRST_PORT: u16 = 20000;
const BLOCKS: u16 = 100;
const BLOCK_SIZE: u16 = 100;

/// Ports that only one check uses, for as long as the file is locked. An app takes a while to
/// listen on its port, and until then another check couldn't see that it's taken.
struct Ports {
    first: u16,
    _lock: File,
}

impl Ports {
    fn reserve() -> Option<Self> {
        for block in 0..BLOCKS {
            let name = format!("backend-checker-ports-{block}.lock");
            // Another user's file can't be opened, and then the ports aren't free either.
            let Ok(lock) = File::create(std::env::temp_dir().join(name)) else {
                continue;
            };
            if lock.try_lock().is_ok() {
                let first = FIRST_PORT + block * BLOCK_SIZE;
                return Some(Self { first, _lock: lock });
            }
        }
        None
    }
}

fn free_port() -> Result<u16> {
    static PORTS: LazyLock<Option<Ports>> = LazyLock::new(Ports::reserve);
    static USED: AtomicU16 = AtomicU16::new(0);
    let Some(Ports { first, .. }) = &*PORTS else {
        bail!("no free ports, {BLOCKS} checks are running already");
    };
    for _ in 0..BLOCK_SIZE {
        let port = first + USED.fetch_add(1, Ordering::Relaxed) % BLOCK_SIZE;
        // On Windows a port can still be bound while a program listens on it for all addresses.
        if !is_used(port) && TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return Ok(port);
        }
    }
    bail!("no free port from {first} on")
}

/// Whether something listens on it. Without the timeout, Windows only says no after two seconds.
pub fn is_used(port: u16) -> bool {
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&address, Duration::from_millis(50)).is_ok()
}

fn last_lines(text: &str) -> String {
    let lines: Vec<_> = text.trim_end().lines().collect();
    lines[lines.len().saturating_sub(20)..].join("\n")
}

/// On Windows every process that's started gets the handles of this one too. A daemon that stays
/// behind would keep them open, and an AI tool that runs the check would wait for it.
#[cfg(windows)]
pub fn keep_own_output() {
    use std::os::windows::io::{AsRawHandle, RawHandle};
    unsafe extern "system" {
        fn SetHandleInformation(handle: RawHandle, mask: u32, flags: u32) -> i32;
    }
    const HANDLE_FLAG_INHERIT: u32 = 1;
    for handle in [
        std::io::stdin().as_raw_handle(),
        std::io::stdout().as_raw_handle(),
        std::io::stderr().as_raw_handle(),
    ] {
        // Fails without a console or a pipe, and then there's nothing to keep.
        unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
    }
}

// The command is often a wrapper (npm, mvnw) that starts the real server, so stopping only the
// child would leave the server running.
#[cfg(windows)]
fn stop_tree(pid: u32) {
    let _ = Command::new("taskkill")
        .args(["/T", "/F", "/PID", &pid.to_string()])
        .output();
}

#[cfg(unix)]
fn stop_tree(pid: u32) {
    let _ = Command::new("kill")
        .args(["-KILL", "--", &format!("-{pid}")])
        .output();
}

/// Kills the process group as soon as the check is gone, since that closes the pipe `read` waits for.
/// Without `--` for `kill`, which the shell of Debian and Ubuntu takes for a number.
#[cfg(unix)]
fn watch(group: u32) -> io::Result<Child> {
    shell(&format!("read _; kill -KILL -{group}"))
        .stdin(Stdio::piped())
        .spawn()
}

#[cfg(windows)]
pub fn shell(command: &str) -> Command {
    use std::os::windows::process::CommandExt;
    let mut shell = Command::new("cmd");
    // cmd has its own quoting rules, so the command goes through unescaped.
    shell.raw_arg(format!("/S /C \"{command}\""));
    shell
}

#[cfg(unix)]
pub fn shell(command: &str) -> Command {
    use std::os::unix::process::CommandExt;
    let mut shell = Command::new("sh");
    shell.args(["-c", command]).process_group(0);
    shell
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gives_every_check_its_own_ports() {
        let (one, other) = (Ports::reserve().unwrap(), Ports::reserve().unwrap());
        assert_ne!(one.first, other.first);
    }
}
