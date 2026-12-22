use std::path::PathBuf;
use std::time::Duration;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    #[default]
    Created,
    Starting,
    Running,
    Stopping,
    Stopped,
    Exited,
    Failed,
    Crashed,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Stopping => "stopping",
            Self::Stopped => "stopped",
            Self::Exited => "exited",
            Self::Failed => "failed",
            Self::Crashed => "crashed",
        }
    }

    pub fn is_active(self) -> bool {
        matches!(self, Self::Starting | Self::Running | Self::Stopping)
    }

    pub fn is_finished(self) -> bool {
        matches!(self, Self::Stopped | Self::Exited | Self::Failed | Self::Crashed)
    }
}

impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub status: Status,
    pub pid: Option<u32>,
    pub started_at: Option<Timestamp>,
    pub exited_at: Option<Timestamp>,
    pub exit_code: Option<i32>,
    pub exit_signal: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Info {
    pub id: String,
    pub instance_id: Option<String>,
    pub status: Status,
    pub command: String,
    pub args: Vec<String>,
    pub workdir: PathBuf,
    pub pid: Option<u32>,
    pub started_at: Option<Timestamp>,
    pub exited_at: Option<Timestamp>,
    pub exit_code: Option<i32>,
    pub exit_signal: Option<String>,
    pub profile: String,
    pub restarts: u32,
    pub terminal: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HealthState {
    #[default]
    Unknown,
    Healthy,
    Unhealthy,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HealthSnapshot {
    pub state: HealthState,
    pub consecutive_failures: u32,
    pub last_latency: Option<Duration>,
    pub last_probe: Option<Timestamp>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BackoffInfo {
    pub restarts: u32,
    pub window_started_at: Option<Timestamp>,
}
