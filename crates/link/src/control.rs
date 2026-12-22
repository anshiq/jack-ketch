use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use jk_paths::Paths;

use crate::{Client, LinkError};

const READY_TIMEOUT: Duration = Duration::from_secs(10);
const STOP_TIMEOUT: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(50);
const DAEMON: &str = if cfg!(windows) { "jackketchd.exe" } else { "jackketchd" };
const AGENT_ENV_PREFIXES: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_CODE_",
    "CLAUDE_PROJECT_DIR",
    "CLAUDE_PLUGIN_",
    "CODEX_",
    "GEMINI_CLI",
    "QWEN_",
    "CURSOR_",
    "VSCODE_",
    "OPENCODE",
    "WINDSURF_",
    "CODEIUM_",
    "ZED_",
    "CLINE_",
    "ROO_",
    "KILO_",
    "GOOSE_",
    "COPILOT_",
    "MCP_",
    "ELECTRON_RUN_AS_NODE",
    "TERM_PROGRAM",
    "LISTEN_PID",
    "LISTEN_FDS",
    "LISTEN_FDNAMES",
    "NOTIFY_SOCKET",
    "JACK_KETCH_PROJECT",
    "JACK_KETCH_HARNESS",
    "JACK_KETCH_MAX_WAIT_MS",
    "JACK_KETCH_TOOLSET",
    "JACK_KETCH_BIN",
];

#[derive(Clone, Debug)]
pub struct Control {
    paths: Paths,
    socket: PathBuf,
}

pub fn spawn_env(vars: impl Iterator<Item = (String, String)>) -> Vec<(String, String)> {
    vars.filter(|(key, _)| !AGENT_ENV_PREFIXES.iter().any(|prefix| key.starts_with(prefix))).collect()
}

impl Control {
    pub fn user() -> Self {
        let paths = Paths::user();
        let socket = paths.socket();
        Self { paths, socket }
    }

    pub fn with_socket(mut self, socket: impl Into<PathBuf>) -> Self {
        self.socket = socket.into();
        self
    }

    pub fn paths(&self) -> &Paths {
        &self.paths
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    pub fn client(&self, agent: &str) -> Client {
        Client::new(self.socket.clone(), agent)
    }

    pub async fn is_running(&self) -> bool {
        tokio::time::timeout(Duration::from_millis(300), jk_ipc::connect(&self.socket)).await.is_ok_and(|r| r.is_ok())
    }

    pub fn pid(&self) -> Option<u32> {
        let text = std::fs::read_to_string(self.paths.pid_file()).ok()?;
        let pid = text.trim().parse::<u32>().ok()?;
        jk_ipc::pid_alive(pid).then_some(pid)
    }

    pub fn wanted_tcp(&self) -> Option<String> {
        if let Ok(value) = std::env::var("JACKKETCHD_TCP")
            && !value.trim().is_empty()
        {
            return Some(value.trim().to_owned());
        }
        let text = std::fs::read_to_string(self.paths.runtime.join("tcp.want")).ok()?;
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_owned())
    }

    pub fn set_wanted_tcp(&self, address: Option<&str>) -> std::io::Result<()> {
        let path = self.paths.runtime.join("tcp.want");
        match address {
            None => match std::fs::remove_file(&path) {
                Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err),
                _ => Ok(()),
            },
            Some(address) => {
                std::fs::create_dir_all(&self.paths.runtime)?;
                std::fs::write(&path, format!("{address}\n"))
            }
        }
    }

    pub fn binary() -> Result<PathBuf, LinkError> {
        let not_found = |reason: String| LinkError::Unreachable { socket: DAEMON.into(), reason };
        if let Ok(path) = std::env::var("JACKKETCHD_BIN")
            && !path.is_empty()
        {
            return Ok(PathBuf::from(path));
        }
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            let sibling = dir.join(DAEMON);
            if sibling.is_file() {
                return Ok(sibling);
            }
        }
        let path = std::env::var_os("PATH").unwrap_or_default();
        std::env::split_paths(&path)
            .map(|dir| dir.join(DAEMON))
            .find(|candidate| candidate.is_file())
            .ok_or_else(|| not_found("the jackketchd binary was not found next to this program or on PATH".into()))
    }

    pub async fn ensure(&self) -> Result<(), LinkError> {
        if self.is_running().await {
            return Ok(());
        }
        self.spawn().await
    }

    async fn spawn(&self) -> Result<(), LinkError> {
        let failed = |reason: String| LinkError::Unreachable { socket: self.socket.display().to_string(), reason };
        let binary = Self::binary()?;
        let log_path = self.paths.daemon_log();
        if let Some(parent) = log_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .map_err(|err| failed(format!("open {}: {err}", log_path.display())))?;
        let err_log = log.try_clone().map_err(|err| failed(err.to_string()))?;
        let mut command = std::process::Command::new(&binary);
        command.arg("--foreground").arg("--socket").arg(&self.socket);
        if let Some(address) = self.wanted_tcp() {
            command.arg("--tcp").arg(address);
        }
        command.env_clear().envs(spawn_env(std::env::vars())).current_dir("/").stdin(Stdio::null()).stdout(log).stderr(err_log);
        jk_ipc::detach(&mut command);
        let mut child = command.spawn().map_err(|err| failed(format!("spawn {}: {err}", binary.display())))?;
        let deadline = Instant::now() + READY_TIMEOUT;
        while Instant::now() < deadline {
            if self.is_running().await {
                std::thread::spawn(move || child.wait());
                return Ok(());
            }
            if let Ok(Some(status)) = child.try_wait() {
                if self.is_running().await {
                    return Ok(());
                }
                return Err(failed(format!("jackketchd exited during startup ({status}); see {}", log_path.display())));
            }
            tokio::time::sleep(POLL).await;
        }
        std::thread::spawn(move || child.wait());
        Err(failed(format!("timed out waiting for jackketchd; see {}", log_path.display())))
    }

    pub async fn stop(&self) -> Result<u32, String> {
        let pid = self.pid().ok_or_else(|| "daemon not running".to_owned())?;
        if cfg!(windows) {
            self.client("jack-ketch-cli").call("SystemService/Shutdown", serde_json::json!({})).await.map_err(|err| err.to_string())?;
        } else {
            jk_ipc::terminate(pid).map_err(|err| err.to_string())?;
        }
        Ok(pid)
    }

    pub async fn wait_stopped(&self, pid: u32) -> bool {
        let deadline = Instant::now() + STOP_TIMEOUT;
        while Instant::now() < deadline {
            if !jk_ipc::pid_alive(pid) && !self.is_running().await {
                return true;
            }
            tokio::time::sleep(POLL).await;
        }
        false
    }

    pub async fn restart(&self) -> Result<(), String> {
        if let Ok(pid) = self.stop().await
            && !self.wait_stopped(pid).await
        {
            return Err("jackketchd did not stop within 30s".into());
        }
        self.ensure().await.map_err(|err| err.to_string())
    }
}
