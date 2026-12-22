use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use jk_proto::engine::UpdateStatus;

use crate::engine::Engine;

const RECHECK: Duration = Duration::from_secs(600);
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    modified: Option<SystemTime>,
    size: u64,
    inode: u64,
}

fn stamp(path: &std::path::Path) -> Option<Stamp> {
    let meta = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    let inode = std::os::unix::fs::MetadataExt::ino(&meta);
    #[cfg(not(unix))]
    let inode = 0;
    Some(Stamp { modified: meta.modified().ok(), size: meta.len(), inode })
}

#[derive(Default)]
struct Probe {
    last: Option<Stamp>,
    checked: Option<Instant>,
    installed: String,
}

#[derive(Default)]
pub struct ExeWatch {
    boot: OnceLock<(PathBuf, Option<Stamp>)>,
    probe: Mutex<Probe>,
}

fn probe_version(exe: &std::path::Path) -> String {
    let Ok(mut child) = Command::new(exe).arg("--version").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() else {
        return String::new();
    };
    let deadline = Instant::now() + PROBE_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                let mut out = String::new();
                if let Some(mut stdout) = child.stdout.take() {
                    let _ = std::io::Read::read_to_string(&mut stdout, &mut out);
                }
                let line = out.trim().lines().next().unwrap_or_default().to_owned();
                return if line.len() > 64 { String::new() } else { line };
            }
            Ok(Some(_)) => return String::new(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return String::new();
            }
        }
    }
}

impl ExeWatch {
    fn boot(&self) -> &(PathBuf, Option<Stamp>) {
        self.boot.get_or_init(|| {
            let path = std::env::current_exe().unwrap_or_default();
            let initial = stamp(&path);
            (path, initial)
        })
    }

    fn lock(&self) -> MutexGuard<'_, Probe> {
        self.probe.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn executable(&self) -> String {
        self.boot().0.display().to_string()
    }

    pub fn installed_version(&self) -> Option<String> {
        let (path, boot) = self.boot();
        let current = stamp(path)?;
        if Some(current) == *boot {
            return None;
        }
        let mut probe = self.lock();
        if probe.last != Some(current) || probe.checked.is_none_or(|at| at.elapsed() > RECHECK) {
            probe.last = Some(current);
            probe.checked = Some(Instant::now());
            probe.installed = probe_version(path);
        }
        Some(probe.installed.clone())
    }
}

pub fn update_notice(running: &str, installed: &str, processes: usize) -> String {
    let target = if installed.is_empty() { "A new jack-ketch version".to_owned() } else { format!("jack-ketch {installed}") };
    let message = format!(
        "{target} is installed but the daemon is still running {running}. Restarting the daemon (jack-ketch daemon restart) finishes the update"
    );
    match processes {
        0 => format!("{message}; no managed processes are running."),
        1 => format!("{message} and stops the 1 running managed process."),
        n => format!("{message} and stops all {n} running managed processes."),
    }
}

impl Engine {
    pub fn update_status(&self) -> UpdateStatus {
        let exe = &self.inner().exe;
        let processes = self.running_processes();
        let mut status = UpdateStatus {
            running_version: self.version().to_owned(),
            executable: exe.executable(),
            running_processes: processes.len(),
            processes,
            ..UpdateStatus::default()
        };
        let Some(installed) = exe.installed_version() else { return status };
        if !installed.is_empty() && installed == status.running_version {
            status.installed_version = installed;
            return status;
        }
        status.pending = true;
        status.notice = update_notice(&status.running_version, &installed, status.running_processes);
        status.installed_version = installed;
        status
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_match_go() {
        assert_eq!(
            update_notice("0.3.1", "0.4.0", 2),
            "jack-ketch 0.4.0 is installed but the daemon is still running 0.3.1. Restarting the daemon (jack-ketch daemon restart) finishes the update and stops all 2 running managed processes."
        );
        assert!(
            update_notice("0.3.1", "", 0).starts_with("A new jack-ketch version is installed")
                && update_notice("a", "b", 0).ends_with("no managed processes are running.")
        );
        assert!(ExeWatch::default().installed_version().is_none());
    }
}
