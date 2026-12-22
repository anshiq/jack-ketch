use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

fn is_zero_i64(value: &i64) -> bool {
    *value == 0
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

fn is_zero_usize(value: &usize) -> bool {
    *value == 0
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StartRequest {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub app: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub mode: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub command: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub workdir: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub env_file: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub lifetime: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StartResult {
    pub process_id: String,
    pub instance_id: String,
    pub status: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub app: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub mode: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub profile: String,
    pub command: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    pub workdir: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub readiness: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait: Option<StartWait>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub save_suggestion: Option<SaveSuggestion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagnosis: Option<Diagnosis>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StartWait {
    pub mode: String,
    #[serde(skip_serializing_if = "is_false")]
    pub ready: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub exited: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub timeout: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub line: String,
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub waited_ms: u64,
    #[serde(skip_serializing_if = "is_false")]
    pub clamped: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub hint: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StatusResult {
    pub process_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub instance_id: String,
    pub status: String,
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub pid: u32,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub app: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub mode: String,
    pub command: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    pub workdir: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub profile: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub started_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exited_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub restarts: u32,
    pub stdout_lines: usize,
    pub stderr_lines: usize,
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub pgid: u32,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub health: String,
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub consecutive_failures: u32,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub backoff_state: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub restart_policy: String,
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub memory_bytes: u64,
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub cpu_usage_nanos: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagnosis: Option<Diagnosis>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub save_suggestion: Option<SaveSuggestion>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SetRestartPolicyRequest {
    pub process_id: String,
    pub policy: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SetRestartPolicyResult {
    pub process_id: String,
    pub restart_policy: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProcessSummary {
    pub process_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub instance_id: String,
    pub status: String,
    pub command: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub profile: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub app: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub mode: String,
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub pid: u32,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub health: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub started_at: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub workspace_id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ListResult {
    pub processes: Vec<ProcessSummary>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub update_notice: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GetLogsRequest {
    pub process_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub stream: String,
    #[serde(skip_serializing_if = "is_zero_usize")]
    pub lines: usize,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub contains: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub level: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub pattern: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub since: String,
    #[serde(skip_serializing_if = "is_false")]
    pub compact: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LogEntry {
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub id: u64,
    pub timestamp: String,
    pub stream: String,
    pub line: String,
    #[serde(skip_serializing_if = "is_zero_usize")]
    pub count: usize,
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub last_id: u64,
    #[serde(skip_serializing_if = "is_zero_usize")]
    pub folded: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GetLogsResult {
    pub process_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub instance_id: String,
    pub entries: Vec<LogEntry>,
    pub truncated: bool,
    pub returned_lines: usize,
    pub available_lines: usize,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub source: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub cursor: String,
    #[serde(rename = "compacted_lines", skip_serializing_if = "is_zero_usize")]
    pub compacted: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClearLogsResult {
    pub process_id: String,
    pub cleared: bool,
    #[serde(skip_serializing_if = "is_zero_usize")]
    pub removed: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SendStdinResult {
    #[serde(rename = "written_bytes")]
    pub written: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoveProcessRequest {
    pub process_id: String,
    #[serde(skip_serializing_if = "is_false")]
    pub force: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoveProcessResult {
    pub process_id: String,
    pub removed: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WaitForLogRequest {
    pub process_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub contains: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub pattern: String,
    #[serde(skip_serializing_if = "is_false")]
    pub ready: bool,
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub timeout_ms: u64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub since: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub fail_contains: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub fail_pattern: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WaitForLogResult {
    pub matched: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub failed: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub cursor: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub start_cursor: String,
    #[serde(skip_serializing_if = "is_false")]
    pub timeout: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub exited: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entry: Option<LogEntry>,
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub waited_ms: u64,
    #[serde(skip_serializing_if = "is_false")]
    pub clamped: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub still_running: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub hint: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub save_suggestion: Option<SaveSuggestion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagnosis: Option<Diagnosis>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WaitForExitRequest {
    pub process_id: String,
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub timeout_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WaitForExitResult {
    pub exited: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tests: Option<TestSummary>,
    #[serde(skip_serializing_if = "is_false")]
    pub timeout: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub waited_ms: u64,
    #[serde(skip_serializing_if = "is_false")]
    pub clamped: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub still_running: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub hint: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub save_suggestion: Option<SaveSuggestion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagnosis: Option<Diagnosis>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppInfo {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub workdir: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub command: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    pub configured: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub auto: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub autostart: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub lifetime: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub env_sources: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub default_mode: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub modes: Vec<ModeInfo>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ListAppsResult {
    pub apps: Vec<AppInfo>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SignalProcessRequest {
    pub process_id: String,
    pub signal: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SignalProcessResult {
    pub process_id: String,
    pub signal: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProcessEnvRequest {
    pub process_id: String,
    #[serde(skip_serializing_if = "is_false")]
    pub live: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub reveal: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProcessEnvResult {
    pub process_id: String,
    pub live: bool,
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub pid: u32,
    pub env: Vec<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub source: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "is_zero_usize")]
    pub redacted: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OpenShellRequest {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub process_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub app: String,
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub pid: u32,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub shell: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ErrorLocation {
    pub file: String,
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub line: u32,
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub column: u32,
    pub in_project: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ErrorGroup {
    pub fingerprint: String,
    pub kind: String,
    pub message: String,
    pub count: usize,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub first_seen: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub last_seen: String,
    pub first_id: u64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub stream: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub locations: Vec<ErrorLocation>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sample: Vec<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub new: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GetErrorsRequest {
    pub process_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub since: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub baseline: String,
    #[serde(skip_serializing_if = "is_zero_usize")]
    pub limit: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GetErrorsResult {
    pub process_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub instance_id: String,
    pub groups: Vec<ErrorGroup>,
    pub total_errors: usize,
    #[serde(skip_serializing_if = "is_zero_usize")]
    pub new_groups: usize,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub scanned_from: String,
    pub cursor: String,
    #[serde(skip_serializing_if = "is_false")]
    pub truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TestSummary {
    pub framework: String,
    pub passed: u64,
    pub failed: u64,
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub skipped: u64,
    pub total: u64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EventDto {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub process_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub instance_id: String,
    pub timestamp: String,
    pub payload: Value,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SubscribeEventsRequest {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub process_id: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub types: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub since: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SubscribeEventsResult {
    pub subscription_id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GetEventsRequest {
    pub subscription_id: String,
    #[serde(skip_serializing_if = "is_zero_usize")]
    pub limit: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GetEventsResult {
    pub subscription_id: String,
    pub events: Vec<EventDto>,
    pub dropped: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EventStats {
    pub subscriptions: usize,
    pub dropped: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UnsubscribeEventsRequest {
    pub subscription_id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UnsubscribeEventsResult {
    pub subscription_id: String,
    pub unsubscribed: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AuditEntry {
    pub time: String,
    pub tool: String,
    #[serde(skip_serializing_if = "Value::is_null")]
    pub args: Value,
    pub result: String,
    pub duration_ms: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub caller: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GetAuditLogRequest {
    #[serde(skip_serializing_if = "is_zero_usize")]
    pub lines: usize,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub contains: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AuditLogResult {
    pub lines: usize,
    pub entries: Vec<AuditEntry>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProcessStats {
    pub process_id: String,
    pub status: String,
    pub command: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub profile: String,
    pub restarts: u32,
    pub stdout_lines: usize,
    pub stderr_lines: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuntimeStats {
    pub total_processes: usize,
    pub processes_by_status: BTreeMap<String, usize>,
    pub processes: Vec<ProcessStats>,
    pub log_store_dropped: u64,
    pub forward_dropped: u64,
    pub subscription_drops: u64,
    pub uptime_seconds: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EnvSourceSpec {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub file: String,
    #[serde(skip_serializing_if = "is_false")]
    pub optional: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub vars: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CheckSpec {
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub method: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub url: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub tcp: String,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub body: String,
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub expect_status: u32,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub expect_contains: String,
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub timeout_ms: u64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub credential: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModeInfo {
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub workdir: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub env_sources: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub default: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunOutcome {
    pub process_id: String,
    pub status: String,
    pub ready: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub ready_line: String,
    pub has_readiness: bool,
    pub uptime_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub health: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub profile: String,
    pub success: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub kind: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SaveSuggestion {
    pub process_id: String,
    pub kind: String,
    pub reason: String,
    pub app: String,
    pub mode: String,
    pub new_app: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub mode_exists: bool,
    #[serde(rename = "type", skip_serializing_if = "String::is_empty")]
    pub app_type: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub workdir: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub env_sources: Vec<EnvSourceSpec>,
    pub toml: String,
    pub ask: String,
    pub next: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SaveRunRequest {
    pub process_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub action: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub app: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub mode: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub scope: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(skip_serializing_if = "is_false")]
    pub set_default: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub overwrite: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub env_sources: Vec<EnvSourceSpec>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<CheckSpec>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SaveRunResult {
    pub saved: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub dismissed: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub app: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub mode: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub scope: String,
    #[serde(skip_serializing_if = "is_false")]
    pub new_app: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub replaced: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub unchanged: bool,
    #[serde(skip_serializing_if = "is_zero_i64")]
    pub revision: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub toml: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub start_with: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub message: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SuggestedFix {
    pub kind: String,
    pub description: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub command: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub workdir: String,
    pub needs_approval: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MissingEnvVar {
    pub key: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub hint: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub example: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub source: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub add_to: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServiceHint {
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub host: String,
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub port: u32,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub image: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub run_hint: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub project_app: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Issue {
    pub category: String,
    pub summary: String,
    pub actor: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fixes: Vec<SuggestedFix>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Diagnosis {
    pub process_id: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub failing: bool,
    pub category: String,
    pub actor: String,
    pub summary: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<Issue>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub missing_env: Vec<MissingEnvVar>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub env_files: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<ServiceHint>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tail: Vec<String>,
    pub guidance: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProbeRequest {
    pub process_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub method: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub url: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub tcp: String,
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub port: u32,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub body: String,
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub expect_status: u32,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub expect_contains: String,
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub timeout_ms: u64,
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub settle_ms: u64,
    #[serde(skip_serializing_if = "is_zero_usize")]
    pub max_body_bytes: usize,
    #[serde(skip_serializing_if = "is_false")]
    pub confirmed: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub credential: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProbeResult {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub process_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub method: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub url: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub tcp: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub status: u32,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub status_text: String,
    pub duration_ms: i64,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub body: String,
    #[serde(skip_serializing_if = "is_zero_usize")]
    pub body_bytes: usize,
    #[serde(skip_serializing_if = "is_false")]
    pub body_truncated: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<String>,
    pub logs: Vec<LogEntry>,
    #[serde(skip_serializing_if = "is_false")]
    pub logs_truncated: bool,
    #[serde(skip_serializing_if = "is_zero_usize")]
    pub error_logs: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub listening_ports: Vec<u16>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub process_status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check: Option<CheckSpec>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub credential: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub credential_status: String,
    #[serde(skip_serializing_if = "is_false")]
    pub credential_refreshed: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub credential_hint: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunChecksRequest {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub process_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub app: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub mode: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub names: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunChecksResult {
    pub process_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub app: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub mode: String,
    pub passed: usize,
    pub failed: usize,
    pub results: Vec<ProbeResult>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CredentialField {
    pub name: String,
    pub kind: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub target: String,
    pub secret: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub value: String,
    pub has_value: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub keep: bool,
    #[serde(skip_serializing_if = "is_zero_i64")]
    pub expires_at: i64,
    #[serde(skip_serializing_if = "is_zero_i64")]
    pub updated_at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CredentialExtract {
    pub source: String,
    pub path: String,
    pub field: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub kind: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub target: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub expires_in_path: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CredentialRecipe {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub method: String,
    pub url: String,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub body: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub extract: Vec<CredentialExtract>,
    #[serde(skip_serializing_if = "is_zero_i64")]
    pub ttl_seconds: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CredentialCookie {
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub value: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub host: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub path: String,
    #[serde(skip_serializing_if = "is_zero_i64")]
    pub expires: i64,
    #[serde(skip_serializing_if = "is_false")]
    pub secure: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CredentialProfile {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub environment: String,
    pub default: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub apps: Vec<String>,
    pub fields: Vec<CredentialField>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recipe: Option<CredentialRecipe>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cookies: Vec<CredentialCookie>,
    pub capture_cookies: bool,
    pub status: String,
    #[serde(skip_serializing_if = "is_zero_i64")]
    pub expires_at: i64,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(skip_serializing_if = "is_zero_i64")]
    pub last_used_at: i64,
    #[serde(skip_serializing_if = "is_zero_i64")]
    pub last_refresh_at: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub last_error: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ListCredentialsResult {
    pub profiles: Vec<CredentialProfile>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub hint: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpsertCredentialRequest {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub environment: String,
    #[serde(skip_serializing_if = "is_false")]
    pub default: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub apps: Vec<String>,
    pub fields: Vec<CredentialField>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recipe: Option<CredentialRecipe>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture_cookies: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeystoreStatus {
    pub backend: String,
    pub active: String,
    pub keychain_available: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub keychain_tool: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub keychain_error: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub key_path: String,
    #[serde(skip_serializing_if = "is_false")]
    pub key_missing: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CredentialProxy {
    pub id: String,
    pub profile: String,
    pub upstream: String,
    pub url: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub label: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub requests: u64,
    pub refreshes: u64,
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub last_status: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StartCredentialProxyRequest {
    pub profile: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub upstream: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub process_id: String,
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub port: u32,
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub ttl_minutes: u64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub label: String,
    #[serde(skip_serializing_if = "is_false")]
    pub confirmed: bool,
}
