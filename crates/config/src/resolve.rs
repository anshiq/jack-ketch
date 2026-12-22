use std::collections::BTreeMap;

use serde::Serialize;

use crate::model::{AlertRule, App, ProjectConfig, RuntimeConfig};
use crate::validate::{ValidationError, parse};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Layer {
    Project,
    Workspace,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Resolved {
    pub apps: BTreeMap<String, App>,
    pub provenance: BTreeMap<String, Layer>,
    pub warnings: Vec<String>,
    pub redact: Vec<String>,
    pub alerts: Vec<AlertRule>,
    pub runtime: RuntimeConfig,
}

pub fn resolve(project: Option<&str>, workspace: Option<&str>) -> Result<Resolved, Vec<ValidationError>> {
    let mut resolved = Resolved::default();
    for (text, layer) in [(project, Layer::Project), (workspace, Layer::Workspace)] {
        let Some(text) = text.filter(|text| !text.trim().is_empty()) else { continue };
        let config = parse(text)?;
        apply(&mut resolved, &config, layer);
    }
    Ok(resolved)
}

fn apply(resolved: &mut Resolved, config: &ProjectConfig, layer: Layer) {
    resolved.runtime.overlay(&config.runtime);
    resolved.warnings.extend(deprecation_warnings(config));
    for (name, app) in &config.apps {
        merge_app(resolved.apps.entry(name.clone()).or_default(), app);
        resolved.provenance.insert(format!("apps.{name}"), layer);
    }
    for pattern in &config.logging.redact {
        if !resolved.redact.contains(pattern) {
            resolved.redact.push(pattern.clone());
        }
    }
    resolved.alerts.extend(config.alerts.iter().cloned());
}

pub fn deprecation_warnings(config: &ProjectConfig) -> Vec<String> {
    let runtime = &config.runtime;
    let present = [
        ("daemon", runtime.daemon),
        ("log_store", runtime.log_store.is_some()),
        ("db_path", runtime.db_path.is_some()),
        ("db_max_age_days", runtime.db_max_age_days.is_some()),
        ("db_max_mb", runtime.db_max_mb.is_some()),
        ("metrics", runtime.metrics.is_some()),
        ("http", !runtime.http.is_empty()),
    ];
    present
        .into_iter()
        .filter(|(_, set)| *set)
        .map(|(key, _)| format!("runtime.{key} is daemon-wide in v3 (jackketchd config) and is ignored here"))
        .collect()
}

pub fn merge_app(dst: &mut App, src: &App) {
    macro_rules! take {
        ($($field:ident),*) => {
            $(if src.$field.is_some() { dst.$field.clone_from(&src.$field); })*
        };
    }
    take!(
        description,
        kind,
        workdir,
        command,
        env_file,
        env,
        env_sources,
        readiness,
        lifetime,
        reload,
        depends_on,
        default_mode,
        health_check,
        restart,
        limits,
        watch,
        ports,
        checks
    );
    dst.pty |= src.pty;
    dst.autostart |= src.autostart;
    for (name, mode) in &src.modes {
        dst.modes.insert(name.clone(), mode.clone());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChangeKind {
    Added,
    Removed,
    RestartRequired,
    AppliedLive,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AppChange {
    pub app: String,
    pub kind: ChangeKind,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<&'static str>,
    #[serde(rename = "affected_process_ids", skip_serializing_if = "Vec::is_empty")]
    pub affected: Vec<String>,
}

const RESTART_FIELDS: [&str; 9] = ["command", "workdir", "env", "env_file", "env_sources", "modes", "limits", "type", "ports"];

pub fn diff_app(a: &App, b: &App) -> Vec<&'static str> {
    let mut fields = Vec::new();
    let mut add = |name: &'static str, equal: bool| {
        if !equal {
            fields.push(name);
        }
    };
    add("type", a.kind == b.kind);
    add("workdir", a.workdir() == b.workdir());
    add("command", a.command() == b.command());
    add("env_file", a.env_file == b.env_file);
    add("env", a.env.clone().unwrap_or_default() == b.env.clone().unwrap_or_default());
    add("readiness", a.readiness() == b.readiness());
    add("health_check", a.health_check == b.health_check);
    add("restart", a.restart == b.restart);
    add("limits", a.limits == b.limits);
    add("lifetime", a.lifetime() == b.lifetime());
    add("reload", a.reload() == b.reload());
    add("pty", a.pty == b.pty);
    add("watch", a.watch == b.watch);
    add("description", a.description == b.description);
    add("default_mode", a.default_mode == b.default_mode);
    add("env_sources", a.env_sources() == b.env_sources());
    add("checks", a.checks() == b.checks());
    add("modes", a.modes == b.modes);
    add("ports", a.ports == b.ports);
    fields.sort_unstable();
    fields
}

pub fn plan(old: &BTreeMap<String, App>, new: &BTreeMap<String, App>, running: &BTreeMap<String, Vec<String>>) -> Vec<AppChange> {
    let affected = |name: &str| running.get(name).cloned().unwrap_or_default();
    let mut out = Vec::new();
    for (name, app) in new {
        let Some(previous) = old.get(name) else {
            out.push(AppChange { app: name.clone(), kind: ChangeKind::Added, fields: Vec::new(), affected: Vec::new() });
            continue;
        };
        let fields = diff_app(previous, app);
        if fields.is_empty() {
            continue;
        }
        let kind =
            if fields.iter().any(|field| RESTART_FIELDS.contains(field)) { ChangeKind::RestartRequired } else { ChangeKind::AppliedLive };
        out.push(AppChange { app: name.clone(), kind, fields, affected: affected(name) });
    }
    for name in old.keys().filter(|name| !new.contains_key(*name)) {
        out.push(AppChange { app: name.clone(), kind: ChangeKind::Removed, fields: Vec::new(), affected: affected(name) });
    }
    out.sort_by(|a, b| a.app.cmp(&b.app));
    out
}
