use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};

use jk_config::{App, EnvLayer, LabeledEnvSource, Profile, Registry, RuntimeConfig, merge_env, parse_env_file, parse_nul_env, redact_env};
use jk_logs::{Entry, Query, Sink, StreamFilter, compact, filter_by_level};
use jk_logstore::{Janitor, OtlpForwarder, Retention, SqliteSink, StdoutForwarder, Tee};
use jk_proto::api::{
    AppInfo, ClearLogsResult, GetEventsResult, GetLogsRequest, GetLogsResult, ListAppsResult, ListResult, LogEntry, OpenShellRequest,
    ProcessEnvRequest, ProcessEnvResult, ProcessStats, ProcessSummary, RemoveProcessResult, RuntimeStats, SendStdinResult,
    SetRestartPolicyRequest, SetRestartPolicyResult, SignalProcessRequest, SignalProcessResult, StartRequest, StartResult, StatusResult,
    SubscribeEventsRequest, SubscribeEventsResult, UnsubscribeEventsResult, WaitForExitRequest, WaitForExitResult, WaitForLogRequest,
    WaitForLogResult,
};
use jk_supervisor::{
    HealthSpec, HealthState, Io, ManagedProcess, Manager, Options, ResourceLimits, RestartSpec, Signal, StartSpec, Status, Supervision,
};
use regex::Regex;
use serde_json::{Value, json};

use crate::audit::{Auditor, NoAudit, redact_args};
use crate::error::{Error, Result, invalid};
use crate::metrics::{self, MetricsEndpoint};
use crate::policy::{Denial, Policy};
use crate::subscriptions::Subscriptions;

pub const MAX_STDIN_BYTES: usize = 64 * 1024;
pub const DEFAULT_WAIT: Duration = Duration::from_secs(30);
pub const MAX_WAIT: Duration = Duration::from_secs(600);
const SHELL_ENV_TIMEOUT: Duration = Duration::from_secs(3);
const JANITOR_INTERVAL: Duration = Duration::from_secs(3600);
const SHELL_ROWS: u16 = 24;
const SHELL_COLS: u16 = 80;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Loaded {
    pub apps: BTreeMap<String, App>,
    pub runtime: RuntimeConfig,
    pub project_dir: PathBuf,
    pub state_dir: PathBuf,
}

impl Loaded {
    pub fn names(&self) -> Vec<String> {
        self.apps.keys().cloned().collect()
    }

    pub fn abs(&self, dir: &str) -> PathBuf {
        if dir.is_empty() {
            return self.project_dir.clone();
        }
        let path = Path::new(dir);
        if path.is_absolute() { path.to_path_buf() } else { self.project_dir.join(path) }
    }

    fn state_dir(&self) -> PathBuf {
        if self.state_dir.as_os_str().is_empty() { self.project_dir.join(".jack-ketch") } else { self.state_dir.clone() }
    }
}

pub(crate) type LineMatcher = Box<dyn Fn(&str) -> bool + Send + Sync>;
pub type PortOwner = Arc<dyn Fn(u16) -> String + Send + Sync>;
pub type StartGuard = Arc<dyn Fn(&StartSpec) -> Result<(), String> + Send + Sync>;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Origin {
    pub(crate) app: String,
    pub(crate) mode: String,
    pub(crate) requested_mode: String,
    pub(crate) env: Vec<String>,
    pub(crate) env_file: String,
    pub(crate) env_files: Vec<String>,
}

struct Hooks {
    port_owner: Option<PortOwner>,
    start_guard: Option<StartGuard>,
    auditor: Arc<dyn Auditor>,
}

pub(crate) struct Prepared {
    pub(crate) spec: StartSpec,
    pub(crate) source: BTreeMap<String, String>,
    pub(crate) env_files: Vec<String>,
}

struct Archive {
    primary: Option<Arc<SqliteSink>>,
    tee: Option<Arc<Tee>>,
    sink: Option<Arc<dyn Sink>>,
    janitor: Option<Janitor>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BaseEnv {
    pub vars: Vec<String>,
    pub name: String,
}

impl BaseEnv {
    pub fn parent() -> Self {
        Self { vars: std::env::vars().map(|(key, value)| format!("{key}={value}")).collect(), name: "parent".into() }
    }

    pub fn capture(runtime: &RuntimeConfig) -> Self {
        if runtime.shell_env() != "login" {
            return Self::parent();
        }
        let shell = std::env::var("SHELL").unwrap_or_default();
        match jk_config::capture_shell_env(&shell, SHELL_ENV_TIMEOUT) {
            Ok(vars) => Self { vars, name: "shell".into() },
            Err(err) => {
                tracing::warn!(%err, "shell env capture failed; falling back to the daemon environment");
                Self::parent()
            }
        }
    }
}

pub struct Runtime {
    config: RwLock<Arc<Loaded>>,
    policy: RwLock<Arc<Policy>>,
    manager: Manager,
    profiles: &'static Registry,
    archive: Mutex<Archive>,
    subscriptions: Subscriptions,
    metrics: Option<MetricsEndpoint>,
    started: Instant,
    base_env: BaseEnv,
    env_sources: Mutex<HashMap<String, BTreeMap<String, String>>>,
    origins: Mutex<HashMap<String, Origin>>,
    hooks: RwLock<Hooks>,
    credentials: RwLock<Option<jk_credentials::Scope>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn build_archive(loaded: &Loaded) -> Archive {
    let runtime = &loaded.runtime;
    let mut primary = None;
    let mut janitor = None;
    if runtime.log_store() == "sqlite" {
        let path = match runtime.db_path.as_deref().filter(|p| !p.is_empty()) {
            Some(path) => loaded.abs(path),
            None => loaded.state_dir().join("logs.db"),
        };
        match SqliteSink::open(&path) {
            Ok(sink) => {
                let retention = Retention {
                    max_age: Some(Duration::from_secs(u64::from(runtime.db_max_age_days()) * 86_400)).filter(|d| !d.is_zero()),
                    max_bytes: Some(runtime.db_max_mb() * 1024 * 1024).filter(|b| *b > 0),
                };
                if let Err(err) = sink.retain(retention) {
                    tracing::warn!(%err, path = %path.display(), "logstore: initial retain failed");
                }
                janitor = Some(sink.start_janitor(JANITOR_INTERVAL));
                primary = Some(sink);
            }
            Err(err) => tracing::warn!(%err, path = %path.display(), "log_store=sqlite failed to open, falling back to memory"),
        }
    }
    let primary_sink: Option<Arc<dyn Sink>> = primary.clone().map(|sink| sink as Arc<dyn Sink>);
    let mut forwarders: Vec<Arc<dyn jk_logstore::Forwarder>> = Vec::new();
    if runtime.log_forward.stdout {
        match StdoutForwarder::stdout() {
            Ok(forwarder) => forwarders.push(Arc::new(forwarder)),
            Err(err) => tracing::warn!(%err, "log_forward.stdout unavailable"),
        }
    }
    if let Some(endpoint) = runtime.log_forward.otlp.as_deref().filter(|e| !e.is_empty()) {
        match OtlpForwarder::new(endpoint) {
            Ok(forwarder) => forwarders.push(Arc::new(forwarder)),
            Err(err) => tracing::warn!(%err, endpoint, "log_forward.otlp unavailable"),
        }
    }
    if forwarders.is_empty() {
        return Archive { sink: primary_sink, primary, tee: None, janitor };
    }
    let tee = Arc::new(Tee::new(primary_sink, forwarders));
    Archive { sink: Some(Arc::clone(&tee) as Arc<dyn Sink>), primary, tee: Some(tee), janitor }
}

pub(crate) fn timestamp(value: jiff::Timestamp) -> String {
    value.to_string()
}

pub(crate) fn to_api_entry(entry: &Entry) -> LogEntry {
    LogEntry {
        id: entry.id,
        timestamp: timestamp(entry.timestamp),
        stream: entry.stream.as_str().to_owned(),
        line: entry.line.clone(),
        ..LogEntry::default()
    }
}

pub(crate) fn health_name(state: HealthState) -> &'static str {
    match state {
        HealthState::Unknown => "unknown",
        HealthState::Healthy => "healthy",
        HealthState::Unhealthy => "unhealthy",
    }
}

fn parse_stream(stream: &str) -> StreamFilter {
    match stream {
        "stdout" => StreamFilter::Stdout,
        "stderr" => StreamFilter::Stderr,
        _ => StreamFilter::All,
    }
}

pub(crate) fn resolve_since(since: &str, process: &ManagedProcess, wait: bool) -> Result<u64> {
    let trimmed = since.trim();
    match trimmed.to_lowercase().as_str() {
        "" => Ok(if wait { process.entry_from() } else { 0 }),
        "all" | "start" | "beginning" => Ok(0),
        "instance" | "restart" | "run" => Ok(process.entry_from()),
        "now" => Ok(process.logs().next_id()),
        _ => trimmed.parse().map_err(|_| {
            invalid(format!("invalid since {since:?}: use a cursor returned by an earlier call, \"instance\", \"now\" or \"all\""))
        }),
    }
}

fn wait_duration(timeout_ms: u64) -> Result<Duration> {
    let timeout = if timeout_ms == 0 { DEFAULT_WAIT } else { Duration::from_millis(timeout_ms) };
    if timeout > MAX_WAIT {
        return Err(invalid(format!("timeout_ms too large (max {})", MAX_WAIT.as_millis())));
    }
    Ok(timeout)
}

fn merge_by_id(older: Vec<Entry>, newer: Vec<Entry>) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::with_capacity(older.len() + newer.len());
    let (mut a, mut b) = (older.into_iter().peekable(), newer.into_iter().peekable());
    loop {
        let next = match (a.peek(), b.peek()) {
            (Some(x), Some(y)) if x.id < y.id => a.next(),
            (Some(x), Some(y)) if x.id > y.id => b.next(),
            (Some(_), Some(_)) => {
                b.next();
                a.next()
            }
            (Some(_), None) => a.next(),
            (None, Some(_)) => b.next(),
            (None, None) => break,
        };
        out.extend(next);
    }
    out
}

fn compile_patterns(patterns: &[String]) -> Vec<Regex> {
    patterns.iter().filter_map(|pattern| Regex::new(pattern).ok()).collect()
}

pub(crate) fn env_pairs(vars: &[String]) -> Vec<(String, String)> {
    vars.iter().filter_map(|kv| kv.split_once('=')).map(|(key, value)| (key.to_owned(), value.to_owned())).collect()
}

pub(crate) fn env_list(spec: &StartSpec) -> Vec<String> {
    spec.env.as_ref().map(|pairs| pairs.iter().map(|(key, value)| format!("{key}={value}")).collect()).unwrap_or_default()
}

fn supervision(app: &App, readiness: Vec<String>) -> Supervision {
    let mut health = HealthSpec::default();
    if let Some(check) = app
        .health_check
        .as_ref()
        .filter(|c| c.http.as_deref().is_some_and(|h| !h.is_empty()) || c.tcp.as_deref().is_some_and(|t| !t.is_empty()))
    {
        health = HealthSpec {
            http: check.http.clone().filter(|h| !h.is_empty()),
            tcp: check.tcp.clone().filter(|t| !t.is_empty()),
            interval: Some(check.interval()),
            timeout: Some(check.timeout()),
            failure_threshold: Some(check.failure_threshold()),
        };
    }
    let restart = app.restart();
    Supervision {
        readiness,
        health,
        restart: RestartSpec {
            policy: restart.policy().parse().unwrap_or_default(),
            backoff: restart.backoff(),
            max_restarts: Some(restart.max_restarts()),
        },
    }
}

fn limits(app: &App) -> ResourceLimits {
    let Some(limits) = &app.limits else { return ResourceLimits::default() };
    ResourceLimits {
        cpu_quota: limits.cpu.as_deref().filter(|c| !c.is_empty()).and_then(|c| jk_config::parse_cpu(c).ok()),
        memory_bytes: limits.memory.as_deref().filter(|m| !m.is_empty()).and_then(|m| jk_config::parse_memory_size(m).ok()),
    }
}

fn start_result(process: &ManagedProcess, readiness: Vec<String>) -> StartResult {
    let info = process.info();
    let spec = process.spec();
    StartResult {
        process_id: info.id,
        instance_id: info.instance_id.unwrap_or_default(),
        status: info.status.as_str().to_owned(),
        app: spec.app.clone().unwrap_or_default(),
        mode: spec.mode.clone().unwrap_or_default(),
        profile: info.profile,
        command: info.command,
        args: info.args,
        workdir: info.workdir.display().to_string(),
        readiness,
        ..StartResult::default()
    }
}

impl Runtime {
    pub fn new(loaded: Loaded) -> Self {
        let base_env = BaseEnv::capture(&loaded.runtime);
        Self::with_base_env(loaded, base_env)
    }

    pub fn with_base_env(loaded: Loaded, base_env: BaseEnv) -> Self {
        let archive = build_archive(&loaded);
        let runtime = &loaded.runtime;
        let manager = Manager::new(Options {
            log_capacity: runtime.log_buffer_lines(),
            default_grace: runtime.stop_grace(),
            max_exited: Some(runtime.max_exited_processes()),
            exited_ttl: runtime.exited_ttl(),
            sink: archive.sink.clone(),
            ..Options::default()
        });
        let metrics = runtime.metrics.as_deref().filter(|address| !address.is_empty()).and_then(|address| {
            match metrics::serve(address, manager.events()) {
                Ok(endpoint) => Some(endpoint),
                Err(err) => {
                    tracing::warn!(%err, address, "metrics endpoint failed; disabling");
                    None
                }
            }
        });
        let policy = Policy::new(&runtime.security, &loaded.project_dir);
        Self {
            subscriptions: Subscriptions::new(manager.events()),
            config: RwLock::new(Arc::new(loaded)),
            policy: RwLock::new(Arc::new(policy)),
            manager,
            profiles: Registry::builtin(),
            archive: Mutex::new(archive),
            metrics,
            started: Instant::now(),
            base_env,
            env_sources: Mutex::new(HashMap::new()),
            origins: Mutex::new(HashMap::new()),
            hooks: RwLock::new(Hooks { port_owner: None, start_guard: None, auditor: Arc::new(NoAudit) }),
            credentials: RwLock::new(None),
        }
    }

    pub fn config(&self) -> Arc<Loaded> {
        Arc::clone(&self.config.read().unwrap_or_else(|poisoned| poisoned.into_inner()))
    }

    pub fn policy(&self) -> Arc<Policy> {
        Arc::clone(&self.policy.read().unwrap_or_else(|poisoned| poisoned.into_inner()))
    }

    pub fn manager(&self) -> &Manager {
        &self.manager
    }

    pub fn profiles(&self) -> &'static Registry {
        self.profiles
    }

    pub fn metrics(&self) -> Option<&MetricsEndpoint> {
        self.metrics.as_ref()
    }

    pub fn archive(&self) -> Option<Arc<SqliteSink>> {
        lock(&self.archive).primary.clone()
    }

    pub fn reload(&self, loaded: Loaded) {
        let previous = self.config();
        self.manager.set_exited_ttl(loaded.runtime.exited_ttl());
        if previous.runtime.security != loaded.runtime.security || previous.project_dir != loaded.project_dir {
            *self.policy.write().unwrap_or_else(|poisoned| poisoned.into_inner()) =
                Arc::new(Policy::new(&loaded.runtime.security, &loaded.project_dir));
        }
        *self.config.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = Arc::new(loaded);
    }

    fn hooks(&self) -> std::sync::RwLockReadGuard<'_, Hooks> {
        self.hooks.read().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn hooks_mut(&self) -> std::sync::RwLockWriteGuard<'_, Hooks> {
        self.hooks.write().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn set_port_owner(&self, owner: PortOwner) {
        self.hooks_mut().port_owner = Some(owner);
    }

    pub(crate) fn port_owner(&self) -> Option<PortOwner> {
        self.hooks().port_owner.clone()
    }

    pub fn set_start_guard(&self, guard: StartGuard) {
        self.hooks_mut().start_guard = Some(guard);
    }

    pub fn set_auditor(&self, auditor: Arc<dyn Auditor>) {
        self.hooks_mut().auditor = auditor;
    }

    pub fn set_credentials(&self, scope: jk_credentials::Scope) {
        *self.credentials.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(scope);
    }

    pub fn credentials(&self) -> Option<jk_credentials::Scope> {
        self.credentials.read().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    pub fn check_reveal(&self, tool: &str, args: Value) -> Result<()> {
        self.check(tool, args, self.policy().reveal())
    }

    pub fn record_audit(&self, tool: &str, args: Value, result: &str, caller: &str) {
        let auditor = Arc::clone(&self.hooks().auditor);
        auditor.record(tool, redact_args(args), result, caller);
    }

    fn check(&self, tool: &str, args: Value, outcome: Result<(), Denial>) -> Result<()> {
        outcome.map_err(|denial| {
            self.record_audit(tool, args, &format!("policy_denied: {}", denial.rule), "facade");
            Error::Denied(denial)
        })
    }

    pub fn process(&self, id: &str) -> Result<Arc<ManagedProcess>> {
        self.manager.get(id).ok_or_else(|| Error::UnknownProcess(id.to_owned()))
    }

    pub(crate) fn origin(&self, id: &str) -> Origin {
        lock(&self.origins).get(id).cloned().unwrap_or_default()
    }

    fn remember(&self, id: &str, source: BTreeMap<String, String>, origin: Origin) {
        lock(&self.env_sources).insert(id.to_owned(), source);
        lock(&self.origins).insert(id.to_owned(), origin);
    }

    pub fn env_files(&self, id: &str) -> Vec<String> {
        self.origin(id).env_files
    }

    fn grace(&self, profile: &Profile) -> Duration {
        self.config().runtime.stop_grace().max(profile.grace())
    }

    fn resolve_workdir(&self, declared: &str) -> Result<PathBuf> {
        let workdir = self.config().abs(declared);
        jk_paths::canonicalize(&workdir)
            .map_err(|err| invalid(format!("workdir {:?}: {err} (resolved from {declared:?})", workdir.display().to_string())))
    }

    fn base_layers(&self) -> Vec<EnvLayer> {
        let mut layers = vec![EnvLayer { name: self.base_env.name.clone(), vars: self.base_env.vars.clone() }];
        let config = self.config();
        if !config.runtime.env.is_empty() {
            layers.push(EnvLayer { name: "runtime.env".into(), vars: config.runtime.env.0.clone() });
        }
        layers
    }

    fn env_chain_layers(&self, chain: &[LabeledEnvSource]) -> Result<(Vec<EnvLayer>, Vec<String>), String> {
        let config = self.config();
        let mut layers = Vec::with_capacity(chain.len());
        let mut files = Vec::new();
        for link in chain {
            let Some(file) = link.source.file.as_deref().filter(|f| !f.is_empty()) else {
                layers
                    .push(EnvLayer { name: link.label.clone(), vars: link.source.vars.as_ref().map(|v| v.0.clone()).unwrap_or_default() });
                continue;
            };
            let path = config.abs(file);
            match parse_env_file(&path) {
                Ok(vars) => {
                    layers.push(EnvLayer { name: link.label.clone(), vars });
                    files.push(file.to_owned());
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound && link.source.optional => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    return Err(format!("env file {file} not found ({}); create it, or mark the source optional: true", path.display()));
                }
                Err(err) => return Err(format!("env file {file}: {err}")),
            }
        }
        Ok((layers, files))
    }

    fn request_env_file(&self, env_file: &str, label: &str, layers: &mut Vec<EnvLayer>, files: &mut Vec<String>) -> Result<()> {
        if env_file.is_empty() {
            return Ok(());
        }
        let vars = parse_env_file(&self.config().abs(env_file)).map_err(|err| invalid(format!("env_file: {err}")))?;
        layers.push(EnvLayer { name: label.into(), vars });
        files.push(env_file.to_owned());
        Ok(())
    }

    pub(crate) fn prepare(&self, request: &StartRequest) -> Result<Prepared> {
        if !request.app.is_empty() {
            return self.prepare_app(request);
        }
        if request.command.is_empty() {
            return Err(invalid("start_process requires either app or command"));
        }
        let workdir = self.resolve_workdir(&request.workdir)?;
        let profile = self.profiles.detect(&workdir);
        let mut layers = self.base_layers();
        let mut env_files = Vec::new();
        self.request_env_file(&request.env_file, "env_file", &mut layers, &mut env_files)?;
        layers.push(EnvLayer { name: "request.env".into(), vars: request.env.clone() });
        let (merged, source) = merge_env(&layers);
        let spec = StartSpec {
            command: request.command.clone(),
            args: request.args.clone(),
            workdir,
            env: Some(env_pairs(&merged)),
            profile: profile.name.to_owned(),
            grace: Some(self.grace(profile)),
            ..StartSpec::default()
        };
        Ok(Prepared { spec, source: source.into_iter().collect(), env_files })
    }

    fn prepare_app(&self, request: &StartRequest) -> Result<Prepared> {
        let config = self.config();
        let name = &request.app;
        let base = config
            .apps
            .get(name)
            .ok_or_else(|| invalid(format!("unknown app {name:?} (configured apps: {})", config.names().join(", "))))?;
        let resolved = base
            .resolve_mode(Some(request.mode.as_str()).filter(|m| !m.is_empty()))
            .map_err(|err| invalid(format!("app {name:?} {err}")))?;
        let app = &resolved.app;
        let workdir = self.resolve_workdir(app.workdir())?;
        let profile = app.kind.as_deref().and_then(|kind| self.profiles.lookup(kind)).unwrap_or_else(|| self.profiles.detect(&workdir));
        let command = if app.command().is_empty() { profile.command(&workdir).unwrap_or_default() } else { app.command().to_vec() };
        let Some((program, args)) = command.split_first() else {
            if resolved.mode.is_none() && !base.modes.is_empty() {
                return Err(invalid(format!(
                    "app {name:?} has no base command; pick a mode ({}) or set default_mode",
                    base.mode_names().join(", ")
                )));
            }
            return Err(invalid(format!("app {name:?} has no start command; set one in the Config page or via apply_config")));
        };
        let mut layers = self.base_layers();
        let (chain, mut env_files) = self.env_chain_layers(&resolved.env_chain).map_err(|err| invalid(format!("app {name:?}: {err}")))?;
        layers.extend(chain);
        self.request_env_file(&request.env_file, "request.env_file", &mut layers, &mut env_files)?;
        layers.push(EnvLayer { name: "request.env".into(), vars: request.env.clone() });
        let (merged, source) = merge_env(&layers);
        let readiness = if app.readiness().is_empty() { profile.readiness() } else { app.readiness().to_vec() };
        let spec = StartSpec {
            command: program.clone(),
            args: args.to_vec(),
            workdir,
            env: Some(env_pairs(&merged)),
            app: Some(name.clone()),
            mode: resolved.mode.clone(),
            profile: profile.name.to_owned(),
            grace: Some(self.grace(profile)),
            supervision: supervision(app, readiness),
            limits: limits(app),
            io: if app.pty { Io::Pty { rows: SHELL_ROWS, cols: SHELL_COLS } } else { Io::Pipes },
        };
        Ok(Prepared { spec, source: source.into_iter().collect(), env_files })
    }

    pub async fn start(&self, request: StartRequest, force: bool) -> Result<StartResult> {
        let prepared = self.prepare(&request)?;
        let spec = &prepared.spec;
        self.check(
            "start_process",
            json!({"command": spec.command, "workdir": spec.workdir.display().to_string()}),
            self.policy().launch(&spec.command, &spec.workdir),
        )?;
        if !force && let Some(guard) = self.hooks().start_guard.clone() {
            guard(spec).map_err(Error::Precondition)?;
        }
        let readiness = spec.supervision.readiness.clone();
        let process = self.manager.start(prepared.spec.clone()).await?;
        let origin = Origin {
            app: spec.app.clone().unwrap_or_default(),
            mode: spec.mode.clone().unwrap_or_default(),
            requested_mode: request.mode,
            env: request.env,
            env_file: request.env_file,
            env_files: prepared.env_files,
        };
        self.remember(process.id(), prepared.source, origin);
        Ok(start_result(&process, readiness))
    }

    pub async fn stop(&self, id: &str) -> Result<()> {
        self.manager.stop(id).await.map_err(|err| self.not_found(id, err))
    }

    fn not_found(&self, id: &str, err: jk_supervisor::Error) -> Error {
        match err {
            jk_supervisor::Error::NotFound(_) => Error::UnknownProcess(id.to_owned()),
            other => Error::Process(other),
        }
    }

    pub async fn restart(&self, id: &str) -> Result<()> {
        let Some(process) = self.manager.get(id) else { return Err(Error::UnknownProcess(id.to_owned())) };
        let mut origin = self.origin(id);
        let mut request = StartRequest {
            app: origin.app.clone(),
            mode: origin.requested_mode.clone(),
            env: origin.env.clone(),
            env_file: origin.env_file.clone(),
            ..StartRequest::default()
        };
        if request.app.is_empty() {
            let current = process.spec();
            let Some(app) = current.app.clone() else { return self.manager.restart(id).await.map_err(|err| self.not_found(id, err)) };
            request.app = app;
            request.mode = current.mode.clone().unwrap_or_default();
        }
        let prepared = self.prepare(&request)?;
        let spec = &prepared.spec;
        self.check(
            "restart_process",
            json!({"command": spec.command, "workdir": spec.workdir.display().to_string()}),
            self.policy().launch(&spec.command, &spec.workdir),
        )?;
        origin.app = spec.app.clone().unwrap_or_default();
        origin.mode = spec.mode.clone().unwrap_or_default();
        self.manager.restart_with(id, Some(prepared.spec.clone())).await.map_err(|err| self.not_found(id, err))?;
        origin.env_files = prepared.env_files;
        self.remember(id, prepared.source, origin);
        Ok(())
    }

    pub fn set_restart_policy(&self, request: &SetRestartPolicyRequest) -> Result<SetRestartPolicyResult> {
        let policy = request.policy.parse()?;
        self.manager.set_restart_policy(&request.process_id, policy).map_err(|err| self.not_found(&request.process_id, err))?;
        Ok(SetRestartPolicyResult { process_id: request.process_id.clone(), restart_policy: request.policy.clone() })
    }

    pub fn signal(&self, request: &SignalProcessRequest) -> Result<SignalProcessResult> {
        let signal: Signal = request.signal.parse()?;
        self.manager.signal(&request.process_id, signal).map_err(|err| self.not_found(&request.process_id, err))?;
        Ok(SignalProcessResult { process_id: request.process_id.clone(), signal: request.signal.clone() })
    }

    pub fn process_env(&self, request: &ProcessEnvRequest) -> Result<ProcessEnvResult> {
        if request.reveal {
            self.check("get_process_env", json!({"process_id": request.process_id, "reveal": true}), self.policy().reveal())?;
        }
        let process = self.process(&request.process_id)?;
        let info = process.info();
        let mut result = ProcessEnvResult {
            process_id: request.process_id.clone(),
            live: request.live,
            pid: info.pid.unwrap_or(0),
            ..ProcessEnvResult::default()
        };
        let vars = if request.live {
            let Some(pid) = info.pid else {
                return Err(invalid(format!("process {:?} has no pid (status {}); cannot read live env", request.process_id, info.status)));
            };
            let data = std::fs::read(format!("/proc/{pid}/environ"))
                .map_err(|err| invalid(format!("read /proc/{pid}/environ: {err} (process may have exited)")))?;
            parse_nul_env(&data)
        } else {
            if let Some(source) = lock(&self.env_sources).get(&request.process_id) {
                result.source = source.clone();
            }
            env_list(&process.spec())
        };
        let (env, redacted) = redact_env(&vars, request.reveal);
        result.env = env;
        result.redacted = redacted;
        Ok(result)
    }

    pub async fn open_shell(&self, request: &OpenShellRequest) -> Result<StartResult> {
        let (workdir, env, profile) = if !request.process_id.is_empty() {
            let process = self.process(&request.process_id)?;
            let spec = process.spec();
            if let Err(err) = std::fs::metadata(&spec.workdir) {
                return Err(invalid(format!("open_shell workdir {:?}: {err}", spec.workdir.display().to_string())));
            }
            (spec.workdir.clone(), env_list(&spec), self.profiles.lookup(&spec.profile).unwrap_or_else(|| self.profiles.generic()))
        } else if !request.app.is_empty() {
            let prepared = self.prepare(&StartRequest { app: request.app.clone(), ..StartRequest::default() })?;
            let profile = self.profiles.lookup(&prepared.spec.profile).unwrap_or_else(|| self.profiles.generic());
            (prepared.spec.workdir.clone(), env_list(&prepared.spec), profile)
        } else if request.pid > 0 {
            let pid = request.pid;
            self.check("open_shell", json!({"pid": pid}), self.policy().pid_attach())?;
            let unavailable = |err: std::io::Error| {
                invalid(format!("open shell for pid {pid}: {err} (process may have exited, or /proc is unavailable)"))
            };
            let cwd = std::fs::read_link(format!("/proc/{pid}/cwd")).map_err(unavailable)?;
            let data = std::fs::read(format!("/proc/{pid}/environ")).map_err(unavailable)?;
            if let Err(err) = std::fs::metadata(&cwd) {
                return Err(invalid(format!("open shell for pid {pid}: workdir {:?}: {err}", cwd.display().to_string())));
            }
            (cwd, parse_nul_env(&data), self.profiles.generic())
        } else {
            return Err(invalid("open_shell requires process_id, app or pid"));
        };
        let shell = [request.shell.clone(), std::env::var("SHELL").unwrap_or_default()]
            .into_iter()
            .find(|s| !s.is_empty())
            .unwrap_or_else(|| "/bin/sh".into());
        self.check(
            "open_shell",
            json!({"shell": shell, "workdir": workdir.display().to_string()}),
            self.policy().launch(&shell, &workdir),
        )?;
        let spec = StartSpec {
            command: shell,
            workdir,
            env: Some(env_pairs(&env)),
            profile: profile.name.to_owned(),
            grace: Some(self.grace(profile)),
            io: Io::Pty { rows: SHELL_ROWS, cols: SHELL_COLS },
            ..StartSpec::default()
        };
        let process = self.manager.start(spec).await?;
        Ok(start_result(&process, Vec::new()))
    }

    pub fn status(&self, id: &str) -> Result<StatusResult> {
        let process = self.process(id)?;
        let info = process.info();
        let spec = process.spec();
        let health = process.health();
        let backoff = process.backoff_info();
        let usage = process.usage().unwrap_or_default();
        Ok(StatusResult {
            process_id: info.id,
            instance_id: info.instance_id.unwrap_or_default(),
            status: info.status.as_str().to_owned(),
            pid: info.pid.unwrap_or(0),
            app: spec.app.clone().unwrap_or_default(),
            mode: spec.mode.clone().unwrap_or_default(),
            command: info.command,
            args: info.args,
            workdir: info.workdir.display().to_string(),
            profile: info.profile,
            started_at: info.started_at.map(timestamp).unwrap_or_default(),
            exited_at: info.exited_at.map(timestamp),
            exit_code: info.exit_code,
            restarts: info.restarts,
            stdout_lines: process.logs().count(jk_logs::Stream::Stdout),
            stderr_lines: process.logs().count(jk_logs::Stream::Stderr),
            pgid: info.pid.unwrap_or(0),
            health: health_name(health.state).to_owned(),
            consecutive_failures: health.consecutive_failures,
            backoff_state: if backoff.restarts > 0 { format!("restarted={} within window", backoff.restarts) } else { String::new() },
            restart_policy: process.restart_policy().as_str().to_owned(),
            memory_bytes: usage.memory_bytes,
            cpu_usage_nanos: usage.cpu_nanos,
            ..StatusResult::default()
        })
    }

    pub fn list(&self) -> ListResult {
        let processes = self
            .manager
            .list()
            .iter()
            .map(|process| {
                let info = process.info();
                let spec = process.spec();
                ProcessSummary {
                    process_id: info.id,
                    instance_id: info.instance_id.unwrap_or_default(),
                    status: info.status.as_str().to_owned(),
                    command: info.command,
                    profile: info.profile,
                    app: spec.app.clone().unwrap_or_default(),
                    mode: spec.mode.clone().unwrap_or_default(),
                    pid: info.pid.unwrap_or(0),
                    health: health_name(process.health().state).to_owned(),
                    exit_code: info.exit_code,
                    started_at: info.started_at.map(timestamp).unwrap_or_default(),
                    workspace_id: String::new(),
                }
            })
            .collect();
        ListResult { processes, update_notice: String::new() }
    }

    fn sink(&self) -> Option<(Arc<dyn Sink>, bool)> {
        let archive = lock(&self.archive);
        let queryable = archive.primary.is_some();
        archive.sink.clone().map(|sink| (sink, queryable))
    }

    pub fn logs(&self, request: &GetLogsRequest) -> Result<GetLogsResult> {
        let process = self.process(&request.process_id)?;
        let runtime = self.config().runtime.clone();
        let buffer = process.logs();
        let filter = parse_stream(&request.stream);
        let max_lines = runtime.max_log_lines();
        let lines = if request.lines == 0 { 100 } else { request.lines }.min(max_lines);
        let from = resolve_since(&request.since, &process, false)?;
        let floor = buffer.next_id();
        let want = lines;
        let lines = if request.compact { (lines * 8).min(max_lines * 8) } else { lines };
        let contains = Some(request.contains.clone()).filter(|c| !c.is_empty());
        let from_id = Some(from).filter(|id| *id > 0);
        let mut source = "memory";
        let (mut entries, available, mut truncated) = if !request.level.is_empty() || !request.pattern.is_empty() {
            let pattern = if request.pattern.is_empty() {
                None
            } else {
                Some(Regex::new(&request.pattern).map_err(|err| invalid(format!("invalid pattern: {err}")))?)
            };
            let all = buffer.query(&Query { stream: filter, contains: contains.clone(), from_id, ..Query::default() });
            let mut entries = filter_by_level(all.entries, &request.level);
            if let Some(pattern) = &pattern {
                entries.retain(|entry| pattern.is_match(&entry.line));
            }
            let available = entries.len();
            let skip = available.saturating_sub(lines);
            (entries.split_off(skip), available, available > lines)
        } else {
            let result = buffer.query(&Query { stream: filter, lines, contains: contains.clone(), from_id, ..Query::default() });
            let (mut entries, mut available, truncated) = (result.entries, result.available, result.truncated);
            let oldest = buffer.oldest_id().unwrap_or(floor);
            if available < lines
                && (from == 0 || from < oldest)
                && let Some((sink, true)) = self.sink()
            {
                let missing = lines - available;
                match sink
                    .query(&request.process_id, &Query { stream: filter, lines: missing, contains, before_id: Some(oldest), from_id: None })
                {
                    Ok(older) if !older.is_empty() => {
                        available += older.len();
                        let mut merged = merge_by_id(older, entries);
                        let skip = merged.len().saturating_sub(lines);
                        merged.drain(..skip);
                        if from > 0 {
                            merged.retain(|entry| entry.id >= from);
                        }
                        entries = merged;
                        source = "memory+db";
                    }
                    Ok(_) => {}
                    Err(err) => tracing::warn!(%err, process_id = %request.process_id, "logstore: back-fill query failed"),
                }
            }
            (entries, available, truncated)
        };
        let compacted = if request.compact {
            let mut compacted = compact(&entries);
            if compacted.len() > want {
                compacted.drain(..compacted.len() - want);
                truncated = true;
            }
            compacted
        } else {
            entries.drain(..).map(|entry| jk_logs::Compacted { last_id: entry.id, count: 1, folded: 0, entry }).collect()
        };
        let max_bytes = runtime.max_log_bytes();
        let mut raw_lines = 0;
        let mut retained = 0usize;
        let mut dropped = false;
        let mut out: std::collections::VecDeque<LogEntry> = std::collections::VecDeque::with_capacity(compacted.len());
        for item in &compacted {
            let mut entry = to_api_entry(&item.entry);
            if item.count > 1 {
                entry.count = item.count;
                entry.last_id = item.last_id;
            }
            entry.folded = item.folded;
            raw_lines += item.count.max(item.folded).max(1);
            retained += entry.line.len() + 64;
            out.push_back(entry);
            while retained > max_bytes && out.len() > 1 {
                if let Some(front) = out.pop_front() {
                    retained -= front.line.len() + 64;
                }
                dropped = true;
            }
        }
        let next = compacted.last().map_or(floor, |last| floor.max(last.last_id + 1));
        let info = process.info();
        let returned = out.len();
        Ok(GetLogsResult {
            process_id: info.id,
            instance_id: info.instance_id.unwrap_or_default(),
            entries: out.into(),
            truncated: truncated || dropped || retained > max_bytes,
            returned_lines: returned,
            available_lines: available,
            source: source.into(),
            cursor: next.to_string(),
            compacted: if request.compact && raw_lines > returned { raw_lines - returned } else { 0 },
        })
    }

    pub fn clear_logs(&self, id: &str, stream: &str) -> Result<ClearLogsResult> {
        let process = self.process(id)?;
        let removed = process.logs().clear(parse_stream(stream));
        Ok(ClearLogsResult { process_id: id.to_owned(), cleared: true, removed })
    }

    pub fn append_log(&self, id: &str, stream: jk_logs::Stream, line: &str) -> Result<()> {
        self.process(id)?.logs().append(stream, line);
        Ok(())
    }

    pub fn send_stdin(&self, id: &str, data: &str) -> Result<SendStdinResult> {
        self.check("send_stdin", json!({"process_id": id}), self.policy().stdin())?;
        let process = self.process(id)?;
        if data.len() > MAX_STDIN_BYTES {
            return Err(invalid(format!("data too large: {} bytes (max {MAX_STDIN_BYTES})", data.len())));
        }
        process.send_stdin(data.as_bytes())?;
        Ok(SendStdinResult { written: data.len() })
    }

    pub async fn remove(&self, id: &str, force: bool) -> Result<RemoveProcessResult> {
        self.manager.remove(id, force).await.map_err(|err| self.not_found(id, err))?;
        lock(&self.env_sources).remove(id);
        lock(&self.origins).remove(id);
        Ok(RemoveProcessResult { process_id: id.to_owned(), removed: true })
    }

    pub(crate) fn readiness_matcher(&self, process: &ManagedProcess) -> Option<LineMatcher> {
        let spec = process.spec();
        if !spec.supervision.readiness.is_empty() {
            let patterns = compile_patterns(&spec.supervision.readiness);
            return Some(Box::new(move |line: &str| patterns.iter().any(|p| p.is_match(line))));
        }
        let profile = self.profiles.lookup(&spec.profile).filter(|p| !p.readiness.is_empty())?;
        Some(Box::new(move |line: &str| profile.is_ready_line(line)))
    }

    fn wait_matcher(&self, request: &WaitForLogRequest, process: &ManagedProcess) -> Result<LineMatcher> {
        if request.ready {
            return self
                .readiness_matcher(process)
                .ok_or_else(|| invalid(format!("process {:?} has no readiness patterns; use contains or pattern instead", process.id())));
        }
        if !request.pattern.is_empty() {
            let pattern = Regex::new(&request.pattern).map_err(|err| invalid(format!("invalid pattern: {err}")))?;
            return Ok(Box::new(move |line: &str| pattern.is_match(line)));
        }
        if !request.contains.is_empty() {
            let needle = request.contains.clone();
            return Ok(Box::new(move |line: &str| line.contains(&needle)));
        }
        Err(invalid("wait_for_log requires one of contains, pattern or ready"))
    }

    fn fail_matcher(request: &WaitForLogRequest) -> Result<Option<LineMatcher>> {
        let pattern = if request.fail_pattern.is_empty() {
            None
        } else {
            Some(Regex::new(&request.fail_pattern).map_err(|err| invalid(format!("invalid fail_pattern: {err}")))?)
        };
        let needle = request.fail_contains.clone();
        if pattern.is_none() && needle.is_empty() {
            return Ok(None);
        }
        Ok(Some(Box::new(move |line: &str| {
            (!needle.is_empty() && line.contains(&needle)) || pattern.as_ref().is_some_and(|p| p.is_match(line))
        })))
    }

    pub async fn wait_for_log(&self, request: &WaitForLogRequest) -> Result<WaitForLogResult> {
        let process = self.process(&request.process_id)?;
        let matcher = self.wait_matcher(request, &process)?;
        let fail = Self::fail_matcher(request)?;
        let timeout = wait_duration(request.timeout_ms)?;
        let start = resolve_since(&request.since, &process, true)?;
        let mut changes = process.logs().subscribe();
        let mut last = start;
        let mut scan = || -> Option<WaitForLogResult> {
            for entry in process.logs().from(last) {
                last = entry.id + 1;
                if fail.as_ref().is_some_and(|fail| fail(&entry.line)) {
                    return Some(WaitForLogResult { failed: true, entry: Some(to_api_entry(&entry)), ..WaitForLogResult::default() });
                }
                if matcher(&entry.line) {
                    return Some(WaitForLogResult { matched: true, entry: Some(to_api_entry(&entry)), ..WaitForLogResult::default() });
                }
            }
            None
        };
        let deadline = tokio::time::Instant::now() + timeout;
        let exited = process.wait_exit();
        tokio::pin!(exited);
        let mut result = loop {
            changes.borrow_and_update();
            if let Some(found) = scan() {
                break found;
            }
            tokio::select! {
                changed = changes.changed() => {
                    if changed.is_err() {
                        exited.as_mut().await;
                        break scan().unwrap_or(WaitForLogResult { exited: true, ..WaitForLogResult::default() });
                    }
                }
                _ = &mut exited => {
                    break scan().unwrap_or(WaitForLogResult { exited: true, ..WaitForLogResult::default() });
                }
                () = tokio::time::sleep_until(deadline) => {
                    break WaitForLogResult { timeout: true, ..WaitForLogResult::default() };
                }
            }
        };
        result.start_cursor = start.to_string();
        result.cursor = last.to_string();
        Ok(result)
    }

    pub async fn wait_for_exit(&self, request: &WaitForExitRequest) -> Result<WaitForExitResult> {
        let process = self.process(&request.process_id)?;
        let timeout = wait_duration(request.timeout_ms)?;
        match tokio::time::timeout(timeout, process.wait_exit()).await {
            Ok(info) => Ok(WaitForExitResult {
                exited: true,
                exit_code: info.exit_code,
                tests: self.test_summary(&process),
                ..WaitForExitResult::default()
            }),
            Err(_) => Ok(WaitForExitResult { timeout: true, ..WaitForExitResult::default() }),
        }
    }

    pub(crate) fn instance_entries(&self, process: &ManagedProcess, max: usize) -> Vec<Entry> {
        let mut entries = process.logs().from(process.entry_from());
        let skip = entries.len().saturating_sub(max);
        entries.drain(..skip);
        entries
    }

    fn test_summary(&self, process: &ManagedProcess) -> Option<jk_proto::api::TestSummary> {
        let lines: Vec<jk_diagnose::ErrLine> = self
            .instance_entries(process, 50_000)
            .into_iter()
            .map(|entry| jk_diagnose::ErrLine {
                id: entry.id,
                time: Some(entry.timestamp),
                stream: entry.stream.as_str().to_owned(),
                text: entry.line,
            })
            .collect();
        jk_diagnose::summarize_tests(&lines)
    }

    pub fn subscribe_events(&self, client: &str, request: &SubscribeEventsRequest) -> Result<SubscribeEventsResult> {
        Ok(SubscribeEventsResult { subscription_id: self.subscriptions.subscribe(client, request)? })
    }

    pub fn get_events(&self, subscription_id: &str, limit: usize) -> Result<GetEventsResult> {
        let (events, dropped) = self.subscriptions.get(subscription_id, limit)?;
        Ok(GetEventsResult { subscription_id: subscription_id.to_owned(), events, dropped })
    }

    pub fn unsubscribe_events(&self, client: &str, subscription_id: &str) -> Result<UnsubscribeEventsResult> {
        self.subscriptions.unsubscribe(client, subscription_id)?;
        Ok(UnsubscribeEventsResult { subscription_id: subscription_id.to_owned(), unsubscribed: true })
    }

    pub fn close_client(&self, client: &str) {
        self.subscriptions.close_client(client);
    }

    pub fn stats(&self) -> RuntimeStats {
        let mut stats = RuntimeStats { uptime_seconds: self.started.elapsed().as_secs(), ..RuntimeStats::default() };
        for process in self.manager.list() {
            let info = process.info();
            stats.total_processes += 1;
            *stats.processes_by_status.entry(info.status.as_str().to_owned()).or_default() += 1;
            stats.processes.push(ProcessStats {
                process_id: info.id,
                status: info.status.as_str().to_owned(),
                command: info.command,
                profile: info.profile,
                restarts: info.restarts,
                stdout_lines: process.logs().count(jk_logs::Stream::Stdout),
                stderr_lines: process.logs().count(jk_logs::Stream::Stderr),
            });
        }
        let archive = lock(&self.archive);
        stats.forward_dropped = archive.tee.as_ref().map_or(0, |tee| tee.forward_dropped());
        stats.log_store_dropped = archive.primary.as_ref().map_or(0, |primary| primary.dropped());
        stats.subscription_drops = self.subscriptions.stats().dropped;
        stats
    }

    pub fn apps(&self) -> ListAppsResult {
        let config = self.config();
        let mut apps = Vec::with_capacity(config.apps.len());
        for (name, app) in &config.apps {
            let workdir = config.abs(app.workdir());
            let workdir = match jk_paths::canonicalize(&workdir) {
                Ok(target) => target,
                Err(err) => {
                    tracing::warn!(app = %name, workdir = %workdir.display(), %err, "list_apps: skipping app with unresolvable workdir");
                    continue;
                }
            };
            let profile = app.kind.as_deref().and_then(|kind| self.profiles.lookup(kind)).unwrap_or_else(|| self.profiles.detect(&workdir));
            let mut info = AppInfo {
                name: name.clone(),
                workdir: workdir.display().to_string(),
                configured: true,
                kind: profile.name.to_owned(),
                ..AppInfo::default()
            };
            crate::assist::describe_app(app, &mut info);
            let command = if app.command().is_empty() { profile.command(&workdir).unwrap_or_default() } else { app.command().to_vec() };
            if let Some((program, args)) = command.split_first() {
                info.command = program.clone();
                info.args = args.to_vec();
            }
            apps.push(info);
        }
        ListAppsResult { apps }
    }

    pub fn is_running(status: Status) -> bool {
        matches!(status, Status::Running | Status::Starting)
    }

    pub async fn shutdown(&self) -> Result<()> {
        self.subscriptions.close();
        let result = self.manager.shutdown(self.config().runtime.shutdown_timeout()).await;
        let mut archive = lock(&self.archive);
        archive.janitor.take();
        if let Some(sink) = archive.sink.take()
            && let Err(err) = sink.close()
        {
            tracing::warn!(%err, "log archive close failed");
        }
        result.map_err(Error::Process)
    }
}
