use std::fs::{self, File};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::database::DatabaseCopy;
use crate::settings::App;

/// A started backend. Dropping it stops the process and everything it started.
pub struct RunningApp {
    child: Child,
    log: PathBuf,
    pub url: String,
}

impl RunningApp {
    pub fn build(app: &App, folder: &Path) -> Result<()> {
        let Some(build) = &app.build else {
            return Ok(());
        };
        let output = shell(build)
            .current_dir(folder)
            .output()
            .with_context(|| format!("can't run {build}"))?;
        if !output.status.success() {
            let text = [output.stdout, output.stderr].concat();
            let text = String::from_utf8_lossy(&text);
            bail!("`{build}` failed\n{}", last_lines(&text));
        }
        Ok(())
    }

    pub fn start(app: &App, folder: &Path, database: Option<&DatabaseCopy>) -> Result<Self> {
        let port = free_port()?;
        let fill = |text: &str| {
            let text = text.replace("{port}", &port.to_string());
            match database {
                Some(copy) => text
                    .replace("{db_port}", &copy.port.to_string())
                    .replace("{db_name}", &copy.name),
                None => text,
            }
        };
        let log = std::env::temp_dir().join(format!("backend-checker-{port}.log"));
        let output = File::create(&log)?;
        let command = fill(&app.start);
        let child = shell(&command)
            .current_dir(folder)
            .envs(app.env.iter().map(|(name, value)| (name, fill(value))))
            .stdin(Stdio::null())
            .stdout(output.try_clone()?)
            .stderr(output)
            .spawn()
            .with_context(|| format!("can't run {command}"))?;
        let mut running = Self {
            child,
            log,
            url: format!("http://127.0.0.1:{port}"),
        };
        running.wait_until_ready(app)?;
        Ok(running)
    }

    fn wait_until_ready(&mut self, app: &App) -> Result<()> {
        let started = Instant::now();
        let url = format!("{}{}", self.url, app.ready);
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(5)))
            .build()
            .into();
        while started.elapsed() < Duration::from_secs(app.ready_seconds) {
            if let Some(status) = self.child.try_wait()? {
                bail!("the app stopped early ({status})\n{}", self.last_output());
            }
            if agent.get(&url).call().is_ok() {
                return Ok(());
            }
            sleep(Duration::from_millis(100));
        }
        bail!(
            "{} didn't answer within {} seconds\n{}",
            app.ready,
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
        stop_tree(self.child.id());
        let _ = self.child.wait();
        let _ = fs::remove_file(&self.log);
    }
}

fn free_port() -> Result<u16> {
    Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

fn last_lines(text: &str) -> String {
    let lines: Vec<_> = text.trim_end().lines().collect();
    lines[lines.len().saturating_sub(20)..].join("\n")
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
