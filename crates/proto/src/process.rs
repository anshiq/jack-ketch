use serde::{Deserialize, Deserializer, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProcessStatus {
    Starting,
    Running,
    Ready,
    Stopped,
    Exited,
    Failed,
    Crashed,
    #[default]
    #[serde(other)]
    Unknown,
}

impl ProcessStatus {
    pub fn is_live(self) -> bool {
        matches!(self, Self::Starting | Self::Running | Self::Ready)
    }

    pub fn is_failure(self) -> bool {
        matches!(self, Self::Failed | Self::Crashed)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Ready => "ready",
            Self::Stopped => "stopped",
            Self::Exited => "exited",
            Self::Failed => "failed",
            Self::Crashed => "crashed",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Process {
    pub id: String,
    pub instance_id: String,
    pub app: String,
    pub workspace_id: String,
    pub project_id: String,
    pub command: String,
    pub args: Vec<String>,
    pub workdir: String,
    pub status: ProcessStatus,
    pub pid: i64,
    pub restarts: u32,
    pub ports: Vec<u16>,
    pub exit_code: Option<i32>,
    pub exit_signal: String,
    pub health: String,
    pub profile: String,
    pub mode: String,
    pub lifetime: String,
    #[serde(deserialize_with = "null_as_empty")]
    pub started_at: String,
    #[serde(deserialize_with = "null_as_empty")]
    pub exited_at: String,
    pub restart_policy: String,
    pub stdout_lines: u64,
    pub stderr_lines: u64,
    pub session_id: String,
    pub stale: bool,
    pub loaded: bool,
    pub saveable: bool,
}

fn null_as_empty<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

impl Process {
    pub fn display_name(&self) -> &str {
        if self.app.is_empty() { &self.command } else { &self.app }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListProcessesRequest {
    pub all_workspaces: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
}

impl ListProcessesRequest {
    pub fn everywhere() -> Self {
        Self { all_workspaces: true, workspace_id: None }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ListProcessesResponse {
    pub processes: Vec<Process>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_status_falls_back() {
        let status: ProcessStatus = serde_json::from_str("\"hibernating\"").expect("status decodes");
        assert_eq!(status, ProcessStatus::Unknown);
    }

    #[test]
    fn process_tolerates_missing_fields() {
        let process: Process = serde_json::from_str(r#"{"id":"proc_1","status":"ready"}"#).expect("process decodes");
        assert_eq!(process.id, "proc_1");
        assert_eq!(process.status, ProcessStatus::Ready);
        assert!(process.ports.is_empty());
    }

    #[test]
    fn absent_times_decode_as_empty() {
        let process: Process =
            serde_json::from_str(r#"{"id":"p","startedAt":null,"exitedAt":null,"exitCode":null,"ports":[3000]}"#).expect("process decodes");
        assert_eq!((process.started_at.as_str(), process.exited_at.as_str(), process.exit_code), ("", "", None));
        assert_eq!(process.ports, vec![3000]);
    }

    #[test]
    fn display_name_prefers_app() {
        let process = Process { app: "api".into(), command: "go".into(), ..Process::default() };
        assert_eq!(process.display_name(), "api");
        let bare = Process { command: "npm".into(), ..Process::default() };
        assert_eq!(bare.display_name(), "npm");
    }

    #[test]
    fn list_request_is_camel_case() {
        let json = serde_json::to_string(&ListProcessesRequest::everywhere()).expect("request encodes");
        assert_eq!(json, r#"{"allWorkspaces":true}"#);
    }
}
