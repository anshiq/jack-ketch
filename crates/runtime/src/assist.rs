use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;
use std::time::Duration;

use jiff::Timestamp;
use jk_config::{App, Check, LabeledEnvSource};
use jk_diagnose::{ErrLine, ErrorScan, Input, Line};
use jk_logs::{Entry, Stream, parse_level};
use jk_proto::api::{AppInfo, Diagnosis, GetErrorsRequest, GetErrorsResult, ModeInfo, RunOutcome};
use jk_supervisor::{HealthState, Status};
use regex::Regex;

use crate::error::Result;
use crate::runtime::{Runtime, env_list, health_name, resolve_since};

const STABLE_AFTER: Duration = Duration::from_secs(10);
const STABLE_WITH_READINESS: Duration = Duration::from_secs(30);
const DIAGNOSE_WINDOW: usize = 400;
const DEFAULT_ERROR_GROUPS: usize = 20;

pub(crate) static STDERR_ERROR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(error|exception|traceback|fatal|panic|refused|ECONNREFUSED|EADDRINUSE)").expect("valid pattern"));
static ERROR_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(error|exception|traceback|panic|fatal)\b|^\s*\[browser\] error:").expect("valid pattern"));

const SERVICE_WORDS: [(&str, &str); 13] = [
    ("postgres", "postgres"),
    ("mysql", "mysql"),
    ("mariadb", "mariadb"),
    ("redis", "redis"),
    ("mongo", "mongodb"),
    ("rabbit", "rabbitmq"),
    ("kafka", "kafka"),
    ("elastic", "elasticsearch"),
    ("memcache", "memcached"),
    ("minio", "minio"),
    ("localstack", "localstack"),
    ("mailpit", "mailpit"),
    ("nats", "nats"),
];

fn recent_stderr_errors(entries: &[Entry]) -> bool {
    entries.iter().rev().filter(|entry| entry.stream == Stream::Stderr).take(50).any(|entry| STDERR_ERROR.is_match(&entry.line))
}

pub fn is_error_line(stream: Stream, line: &str) -> bool {
    match parse_level(line).map(|level| level.as_str()) {
        Some("error") => true,
        Some(_) => false,
        None => ERROR_LINE.is_match(line) && (stream == Stream::Stderr || line.trim().starts_with("[browser]")),
    }
}

fn env_source_labels(chain: &[LabeledEnvSource]) -> Vec<String> {
    chain
        .iter()
        .map(|link| match link.source.file.as_deref().filter(|f| !f.is_empty()) {
            Some(file) => {
                if link.source.optional {
                    format!("file {file} (optional)")
                } else {
                    format!("file {file}")
                }
            }
            None => {
                let keys: Vec<&str> = link
                    .source
                    .vars
                    .iter()
                    .flat_map(|vars| vars.0.iter())
                    .map(|kv| kv.split_once('=').map_or(kv.as_str(), |(k, _)| k))
                    .collect();
                format!("vars {}", keys.join(", "))
            }
        })
        .collect()
}

fn check_names(checks: &[Check]) -> Vec<String> {
    checks.iter().map(|check| check.name.clone()).collect()
}

fn app_modes(app: &App) -> Vec<ModeInfo> {
    let default = app.pick_mode(None).ok().flatten();
    app.mode_names()
        .into_iter()
        .map(|name| {
            let mode = &app.modes[name];
            let mut info = ModeInfo {
                name: name.to_owned(),
                description: mode.description.clone().unwrap_or_default(),
                command: mode.command.clone().unwrap_or_default(),
                workdir: mode.workdir.clone().unwrap_or_default(),
                default: default.as_deref() == Some(name),
                ..ModeInfo::default()
            };
            if let Ok(resolved) = app.resolve_mode(Some(name)) {
                if info.command.is_empty() {
                    info.command = resolved.app.command().to_vec();
                }
                info.env_sources = env_source_labels(&resolved.env_chain);
                info.checks = check_names(resolved.app.checks());
            }
            info
        })
        .collect()
}

pub fn describe_app(app: &App, info: &mut AppInfo) {
    info.description = app.description.clone().unwrap_or_default();
    info.default_mode = app.default_mode.clone().unwrap_or_default();
    info.modes = app_modes(app);
    info.autostart = app.autostart;
    info.lifetime = app.lifetime().to_owned();
    info.depends_on = app.depends_on().to_vec();
    if let Ok(base) = app.resolve_mode(None) {
        info.env_sources = env_source_labels(&base.env_chain);
        info.checks = check_names(base.app.checks());
        if info.default_mode.is_empty()
            && let Some(mode) = base.mode
        {
            info.default_mode = mode;
        }
    }
}

pub fn describe_process(id: &str, app: &str, mode: &str, command: &str) -> String {
    match (app.is_empty(), mode.is_empty()) {
        (false, false) => format!("process {id} (app {app}, mode {mode})"),
        (false, true) => format!("process {id} (app {app})"),
        _ => format!("process {id} ({command})"),
    }
}

impl Runtime {
    pub fn outcome(&self, id: &str) -> Result<RunOutcome> {
        let process = self.process(id)?;
        let info = process.info();
        let health = process.health().state;
        let mut out = RunOutcome {
            process_id: id.to_owned(),
            status: info.status.as_str().to_owned(),
            exit_code: info.exit_code,
            health: health_name(health).to_owned(),
            profile: info.profile.clone(),
            ..RunOutcome::default()
        };
        if let Some(started) = info.started_at {
            let end = info.exited_at.unwrap_or_else(Timestamp::now);
            out.uptime_ms = end.duration_since(started).as_millis().try_into().unwrap_or(i64::MAX);
        }
        let entries = self.instance_entries(&process, 2000);
        if let Some(ready) = self.readiness_matcher(&process) {
            out.has_readiness = true;
            if let Some(entry) = entries.iter().find(|entry| ready(&entry.line)) {
                out.ready = true;
                out.ready_line = entry.line.clone();
            }
        }
        let uptime = Duration::from_millis(u64::try_from(out.uptime_ms).unwrap_or(0));
        let healthy = health != HealthState::Unhealthy;
        let quiet = !recent_stderr_errors(&entries);
        let mut succeed = |kind: &str, reason: &str| {
            out.success = true;
            out.kind = kind.into();
            out.reason = reason.into();
        };
        match info.status {
            Status::Running | Status::Starting => {
                if out.ready && healthy {
                    succeed("server", "ready");
                } else if (!out.has_readiness && uptime >= STABLE_AFTER || out.has_readiness && uptime >= STABLE_WITH_READINESS)
                    && healthy
                    && quiet
                {
                    succeed("server", "stable");
                }
            }
            Status::Exited if info.exit_code == Some(0) => succeed("task", "exit_0"),
            Status::Stopped if out.ready || (!out.has_readiness && uptime >= STABLE_AFTER && quiet) => {
                succeed("server", "ran_until_stopped")
            }
            _ => {}
        }
        Ok(out)
    }

    fn local_port_owner(&self, port: u16) -> String {
        self.manager()
            .list()
            .iter()
            .find(|process| Runtime::is_running(process.info().status) && process.ports().contains(&port))
            .map(|process| {
                let info = process.info();
                let spec = process.spec();
                describe_process(&info.id, spec.app.as_deref().unwrap_or_default(), spec.mode.as_deref().unwrap_or_default(), &info.command)
            })
            .unwrap_or_default()
    }

    pub fn port_owner_of(&self, port: u16) -> String {
        match self.port_owner() {
            Some(owner) => owner(port),
            None => self.local_port_owner(port),
        }
    }

    fn service_apps(&self) -> BTreeMap<String, String> {
        let config = self.config();
        let mut out = BTreeMap::new();
        for (name, app) in &config.apps {
            let haystack = format!("{name} {}", app.command().join(" ")).to_lowercase();
            for (word, key) in SERVICE_WORDS {
                if haystack.contains(word) {
                    out.entry(key.to_owned()).or_insert_with(|| name.clone());
                }
            }
        }
        out
    }

    pub fn diagnose(&self, id: &str) -> Result<Diagnosis> {
        let process = self.process(id)?;
        let info = process.info();
        let spec = process.spec();
        let origin = self.origin(id);
        let app = if origin.app.is_empty() { spec.app.clone().unwrap_or_default() } else { origin.app.clone() };
        let owner = |port: u16| {
            let description = self.port_owner_of(port);
            if info.pid.is_some() && description.contains(id) { String::new() } else { description }
        };
        let input = Input {
            process_id: id.to_owned(),
            status: info.status.as_str().to_owned(),
            exit_code: info.exit_code,
            health: health_name(process.health().state).to_owned(),
            command: info.command.clone(),
            args: info.args.clone(),
            workdir: info.workdir.display().to_string(),
            project_dir: self.config().project_dir.display().to_string(),
            profile: info.profile.clone(),
            app,
            mode: origin.mode.clone(),
            lines: self
                .instance_entries(&process, DIAGNOSE_WINDOW)
                .into_iter()
                .map(|entry| Line { stream: entry.stream.as_str().to_owned(), text: entry.line })
                .collect(),
            env: env_list(&spec),
            env_files: origin.env_files,
            port_owner: Some(&owner),
            service_apps: self.service_apps(),
            ..Input::default()
        };
        Ok(jk_diagnose::analyze(&input))
    }

    pub fn errors(&self, request: &GetErrorsRequest) -> Result<GetErrorsResult> {
        let process = self.process(&request.process_id)?;
        let since = if request.since.is_empty() { "instance" } else { request.since.as_str() };
        let from = resolve_since(since, &process, false)?;
        let mut next = process.logs().next_id();
        let entries = process.logs().from(from);
        let to_lines = |entries: &[Entry]| -> Vec<ErrLine> {
            entries
                .iter()
                .map(|entry| ErrLine {
                    id: entry.id,
                    time: Some(entry.timestamp),
                    stream: entry.stream.as_str().to_owned(),
                    text: entry.line.clone(),
                })
                .collect()
        };
        let info = process.info();
        let project = self.config().project_dir.clone();
        let root = if project.as_os_str().is_empty() { info.workdir.clone() } else { project };
        let limit = if request.limit == 0 { DEFAULT_ERROR_GROUPS } else { request.limit };
        let baseline = if request.baseline.is_empty() {
            None
        } else {
            let base =
                resolve_since(&request.baseline, &process, false).map_err(|err| crate::error::invalid(format!("baseline: {err}")))?;
            let before: Vec<Entry> = process.logs().from(0).into_iter().take_while(|entry| entry.id < base).collect();
            Some(jk_diagnose::fingerprints(&ErrorScan {
                lines: to_lines(&before),
                root: root.clone(),
                workdir: info.workdir.clone(),
                ..ErrorScan::default()
            }))
        };
        let all =
            jk_diagnose::extract_errors(&ErrorScan { lines: to_lines(&entries), root, workdir: info.workdir.clone(), baseline, limit: 0 });
        if let Some(last) = entries.last() {
            next = next.max(last.id + 1);
        }
        let groups: Vec<_> = all.iter().take(limit).cloned().collect();
        Ok(GetErrorsResult {
            process_id: info.id,
            instance_id: info.instance_id.unwrap_or_default(),
            truncated: all.len() > groups.len(),
            groups,
            total_errors: all.iter().map(|group| group.count).sum(),
            new_groups: all.iter().filter(|group| group.new).count(),
            scanned_from: from.to_string(),
            cursor: next.to_string(),
        })
    }

    pub fn error_buckets(&self, id: &str, from: Timestamp, width: Duration, buckets: usize) -> Result<(Vec<usize>, usize)> {
        let process = self.process(id)?;
        let mut out = vec![0; buckets];
        let mut total = 0;
        let width_nanos = width.as_nanos().max(1);
        for entry in process.logs().from(0) {
            if entry.timestamp < from {
                continue;
            }
            let offset = u128::try_from(entry.timestamp.duration_since(from).as_nanos()).unwrap_or(0);
            let Ok(index) = usize::try_from(offset / width_nanos) else { continue };
            if index < buckets && is_error_line(entry.stream, &entry.line) {
                out[index] += 1;
                total += 1;
            }
        }
        Ok((out, total))
    }

    pub fn running_ids(&self) -> HashSet<String> {
        self.manager()
            .list()
            .iter()
            .filter(|process| Runtime::is_running(process.info().status))
            .map(|process| process.id().to_owned())
            .collect()
    }
}
