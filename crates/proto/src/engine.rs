use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

fn is_zero_u16(value: &u16) -> bool {
    *value == 0
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

fn is_zero_i64(value: &i64) -> bool {
    *value == 0
}

fn is_zero_usize(value: &usize) -> bool {
    *value == 0
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct NestedApp {
    pub name: String,
    pub workdir: String,
    pub status: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub parent_app: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub detail: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct NestedSide {
    pub project_id: String,
    pub project_name: String,
    pub workspace_id: String,
    pub path: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct NestedProject {
    pub child: NestedSide,
    pub parent: NestedSide,
    pub apps: Vec<NestedApp>,
    pub running: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MergeReport {
    pub child: NestedSide,
    pub parent: NestedSide,
    pub apps: Vec<NestedApp>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub renamed: BTreeMap<String, String>,
    pub credentials: usize,
    pub running: usize,
    pub applied: bool,
    #[serde(skip_serializing_if = "is_zero_i64")]
    pub revision: i64,
    #[serde(rename = "credentialsMoved", skip_serializing_if = "is_zero_usize")]
    pub moved: usize,
    #[serde(rename = "credentialsSkipped", skip_serializing_if = "is_zero_usize")]
    pub skipped: usize,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub toml: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ManagedRef {
    pub process_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub app: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub mode: String,
    pub status: String,
    pub workspace_id: String,
    pub workspace_path: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DeclaredPort {
    pub workspace_id: String,
    pub workspace_path: String,
    pub app: String,
    pub name: String,
    pub port: u16,
    #[serde(skip_serializing_if = "is_zero_u16")]
    pub default: u16,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PortEntry {
    pub port: u16,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub address: String,
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub pid: u32,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub command: String,
    #[serde(rename = "listening")]
    pub listen: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub managed: Option<ManagedRef>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub declared: Vec<DeclaredPort>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub conflict: String,
    #[serde(rename = "self", skip_serializing_if = "is_false")]
    pub own: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PortsView {
    pub supported: bool,
    pub ports: Vec<PortEntry>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RunningProcess {
    pub process_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub app: String,
    pub command: String,
    pub status: String,
    pub workspace_id: String,
    pub workspace_path: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct UpdateStatus {
    pub pending: bool,
    pub running_version: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub installed_version: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub executable: String,
    pub running_processes: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub processes: Vec<RunningProcess>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub notice: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IgnoreEntry {
    pub path: String,
    pub kind: String,
    pub reason: String,
    pub exists: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GitignoreStatus {
    pub repo: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub repo_root: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub gitignore: String,
    pub missing: Vec<IgnoreEntry>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tracked: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dismissed: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub suggestion: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProposalItem {
    pub app: String,
    pub action: String,
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ConfigProposal {
    pub id: String,
    #[serde(alias = "yaml")]
    pub toml: String,
    pub summary: Vec<ProposalItem>,
    pub created_at: i64,
}
