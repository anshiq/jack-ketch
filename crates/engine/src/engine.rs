use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use jk_config::{ChangeKind, Format, Resolved, detect_format, normalize, plan, validate};
use jk_credentials::{KeySource, ProxyManager, Service};
use jk_runtime::Runtime;
use jk_secrets::{KeyManager, Keychain, SettingStore};
use jk_store::{NewEvent, Store};
use jk_supervisor::{Status, pid_alive, procfs};
use tokio::sync::{broadcast, watch};

use crate::config_sync::{ConfigWrite, LAYER_PROJECT, LAYER_WORKSPACE, put_config};
use crate::sessions::{SESSION_LEASE_GRACE, Sessions};
use crate::settings;
use crate::update::ExeWatch;
use crate::workspace::WorkspaceRuntime;

const REAP_INTERVAL: Duration = Duration::from_secs(60);
const PRUNE_INTERVAL: Duration = Duration::from_secs(3600);
const SESSION_IDLE: Duration = Duration::from_secs(300);
const FORGET_SESSIONS: Duration = Duration::from_secs(3600);
const RUNTIME_IDLE: Duration = Duration::from_secs(600);
const AUDIT_RETENTION: Duration = Duration::from_secs(90 * 86_400);
const SESSION_STOP_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineError(pub String);

impl std::fmt::Display for EngineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for EngineError {}

impl From<String> for EngineError {
    fn from(message: String) -> Self {
        Self(message)
    }
}

impl From<&str> for EngineError {
    fn from(message: &str) -> Self {
        Self(message.to_owned())
    }
}

pub type Result<T, E = EngineError> = std::result::Result<T, E>;

pub struct StoreSettings(pub Arc<Store>);

impl SettingStore for StoreSettings {
    fn setting(&self, key: &str) -> Result<Option<String>, String> {
        self.0.setting(key).map_err(|err| err.to_string())
    }

    fn set_setting(&self, key: &str, value_json: &str) -> Result<(), String> {
        self.0.set_setting(key, value_json).map_err(|err| err.to_string())
    }
}

#[derive(Clone, Default)]
pub struct EngineOptions {
    pub data_dir: PathBuf,
    pub version: String,
    pub keys: Option<Arc<dyn KeySource>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubscriptionBinding {
    pub workspace_id: String,
    pub client: String,
}

pub struct Inner {
    pub(crate) store: Arc<Store>,
    pub(crate) data_dir: PathBuf,
    pub(crate) version: String,
    pub(crate) credentials: Arc<Service>,
    pub(crate) keystore: Option<Arc<KeyManager<StoreSettings>>>,
    pub(crate) proxies: ProxyManager,
    pub(crate) sessions: Sessions,
    pub(crate) exe: ExeWatch,
    runtimes: Mutex<HashMap<String, Arc<WorkspaceRuntime>>>,
    subscriptions: Mutex<HashMap<String, SubscriptionBinding>>,
    project_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    loaded: broadcast::Sender<String>,
    last_busy: Mutex<Instant>,
    closing: watch::Sender<bool>,
}

#[derive(Clone)]
pub struct Engine {
    inner: Arc<Inner>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn now_nanos() -> i64 {
    jiff::Timestamp::now().as_nanosecond().try_into().unwrap_or(i64::MAX)
}

fn free_port() -> std::io::Result<u16> {
    Ok(std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

fn port_free(port: u16) -> bool {
    std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
}

impl Inner {
    pub(crate) fn project_lock(&self, project_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(lock(&self.project_locks).entry(project_id.to_owned()).or_default())
    }

    pub(crate) fn runtimes(&self) -> Vec<Arc<WorkspaceRuntime>> {
        lock(&self.runtimes).values().cloned().collect()
    }

    pub(crate) fn runtime(&self, workspace_id: &str) -> Option<Arc<WorkspaceRuntime>> {
        lock(&self.runtimes).get(workspace_id).cloned()
    }

    fn setting_port(&self, key: &str) -> Option<u16> {
        self.store.setting(key).ok().flatten().and_then(|v| v.trim_matches('"').parse::<u16>().ok()).filter(|p| *p > 0)
    }

    pub(crate) fn allocate_port(&self, workspace_id: &str, name: &str, default: u16) -> Result<u16, String> {
        let key = format!("ports/{workspace_id}/{name}");
        if let Some(port) = self.setting_port(&key) {
            return Ok(port);
        }
        if default > 0 {
            let owner_key = format!("port-owner/{default}");
            let claimed = self.store.setting(&owner_key).ok().flatten().is_some_and(|owner| owner.trim_matches('"') != workspace_id);
            if !claimed && port_free(default) {
                let _ = self.store.set_setting(&key, &default.to_string());
                let _ = self.store.set_setting(&owner_key, &format!("\"{workspace_id}\""));
                return Ok(default);
            }
        }
        let port = free_port().map_err(|err| err.to_string())?;
        let _ = self.store.set_setting(&key, &port.to_string());
        Ok(port)
    }

    pub(crate) fn assigned_port(&self, workspace_id: &str, name: &str) -> Option<u16> {
        self.setting_port(&format!("ports/{workspace_id}/{name}"))
    }

    pub(crate) fn port_owner(&self, port: u16) -> String {
        for workspace in self.runtimes() {
            let Some(runtime) = workspace.loaded_runtime() else { continue };
            for process in runtime.manager().list() {
                let info = process.info();
                if !Runtime::is_running(info.status) || !info.pid.is_some_and(|pid| procfs::listening_ports(pid).contains(&port)) {
                    continue;
                }
                let spec = process.spec();
                let label = match (&spec.app, &spec.mode) {
                    (Some(app), Some(mode)) => format!("app {app}, mode {mode}"),
                    (Some(app), None) => format!("app {app}"),
                    _ => info.command.clone(),
                };
                return format!("process {} ({label}) in {}", info.id, workspace.path().display());
            }
        }
        String::new()
    }

    pub(crate) fn running_duplicate(&self, workspace_id: &str, command: &str, args: &[String], workdir: &Path) -> Option<String> {
        let want = jk_project::clean(workdir);
        for workspace in self.runtimes() {
            if workspace.workspace_id() == workspace_id {
                continue;
            }
            let Some(runtime) = workspace.loaded_runtime() else { continue };
            for process in runtime.manager().list() {
                let info = process.info();
                if !Runtime::is_running(info.status)
                    || info.command != command
                    || info.args != args
                    || jk_project::clean(&info.workdir) != want
                {
                    continue;
                }
                let name =
                    self.store.project(workspace.project_id()).ok().flatten().map_or_else(|| workspace.project_id().to_owned(), |p| p.name);
                return Some(format!("project {name} ({})", workspace.path().display()));
            }
        }
        None
    }

    pub(crate) fn runtime_loaded(&self, workspace: &Arc<WorkspaceRuntime>, runtime: &Arc<Runtime>, resolved: &Resolved) {
        let mut events = runtime.manager().events().subscribe();
        let store = Arc::clone(&self.store);
        let project_id = workspace.project_id().to_owned();
        let workspace_id = workspace.workspace_id().to_owned();
        workspace.add_task(tokio::spawn(async move {
            loop {
                let event = match events.recv().await {
                    Ok(event) => event,
                    Err(broadcast::error::RecvError::Lagged(missed)) => {
                        tracing::warn!(missed, "event forwarding lagged");
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => return,
                };
                let payload = (!event.payload.is_null()).then(|| event.payload.to_string());
                let _ = store.append_event(&NewEvent {
                    ts: event.timestamp.as_nanosecond().try_into().unwrap_or_else(|_| now_nanos()),
                    kind: event.kind.as_str(),
                    project_id: Some(&project_id),
                    workspace_id: Some(&workspace_id),
                    process_id: Some(&event.process_id),
                    instance_id: event.instance_id.as_deref(),
                    session_id: None,
                    payload: payload.as_deref(),
                });
            }
        }));
        crate::alerts::start(workspace, resolved, self.closing.subscribe());
        let _ = self.loaded.send(workspace.workspace_id().to_owned());
    }
}

impl Engine {
    pub fn new(store: Arc<Store>, options: EngineOptions) -> Self {
        let data_dir = if options.data_dir.as_os_str().is_empty() {
            store.path().parent().map(Path::to_path_buf).unwrap_or_default()
        } else {
            options.data_dir.clone()
        };
        let (keystore, keys): (Option<Arc<KeyManager<StoreSettings>>>, Arc<dyn KeySource>) = match options.keys.clone() {
            Some(keys) => (None, keys),
            None => {
                let manager = Arc::new(KeyManager::new(&data_dir, StoreSettings(Arc::clone(&store)), Keychain::system()));
                (Some(Arc::clone(&manager)), manager)
            }
        };
        let credentials = Service::new(Arc::clone(&store), keys);
        let inner = Arc::new(Inner {
            proxies: ProxyManager::new(Arc::clone(&credentials)),
            credentials,
            keystore,
            store,
            data_dir,
            version: options.version,
            sessions: Sessions::default(),
            exe: ExeWatch::default(),
            runtimes: Mutex::new(HashMap::new()),
            subscriptions: Mutex::new(HashMap::new()),
            project_locks: Mutex::new(HashMap::new()),
            loaded: broadcast::Sender::new(64),
            last_busy: Mutex::new(Instant::now()),
            closing: watch::Sender::new(false),
        });
        let engine = Self { inner };
        engine.spawn_reaper();
        engine
    }

    pub(crate) fn inner(&self) -> &Arc<Inner> {
        &self.inner
    }

    pub fn store(&self) -> &Arc<Store> {
        &self.inner.store
    }

    pub fn data_dir(&self) -> &Path {
        &self.inner.data_dir
    }

    pub fn version(&self) -> &str {
        &self.inner.version
    }

    pub fn credentials(&self) -> &Arc<Service> {
        &self.inner.credentials
    }

    pub fn allocate_port(&self, workspace_id: &str, name: &str, default: u16) -> Result<u16, String> {
        self.inner.allocate_port(workspace_id, name, default)
    }

    pub fn keystore(&self) -> Option<&Arc<KeyManager<StoreSettings>>> {
        self.inner.keystore.as_ref()
    }

    pub fn redactor(&self, workspace_id: &str) -> jk_config::Redactor {
        let Some(workspace) = self.loaded_workspace(workspace_id).or_else(|| self.workspace(workspace_id).ok()) else {
            return jk_config::Redactor::new(&[]);
        };
        let patterns = workspace.resolved().map(|r| r.redact).unwrap_or_default();
        let literals = self.inner.credentials.secret_values(workspace.project_id());
        jk_config::Redactor::new(&patterns).with_literals(&literals)
    }

    pub fn proxies(&self) -> &ProxyManager {
        &self.inner.proxies
    }

    pub fn sessions(&self) -> &Sessions {
        &self.inner.sessions
    }

    pub fn subscribe_loaded(&self) -> broadcast::Receiver<String> {
        self.inner.loaded.subscribe()
    }

    pub fn convert_stored_configs(&self) -> (usize, Vec<String>) {
        crate::config_sync::convert_stored_configs(&self.inner.store)
    }

    pub fn close_stale_instances(&self) -> usize {
        self.inner
            .store
            .live_instances()
            .unwrap_or_default()
            .into_iter()
            .filter(|instance| !instance.pid.and_then(|pid| u32::try_from(pid).ok()).is_some_and(pid_alive))
            .filter(|instance| self.inner.store.mark_instance_exited(&instance.id, "daemon-restart").is_ok())
            .count()
    }

    pub fn close_stale_sessions(&self) -> usize {
        self.inner
            .store
            .open_sessions(None)
            .unwrap_or_default()
            .into_iter()
            .filter(|session| self.inner.sessions.get(&session.id).is_none())
            .filter(|session| self.inner.store.close_session(&session.id).is_ok())
            .count()
    }

    pub fn workspace(&self, workspace_id: &str) -> Result<Arc<WorkspaceRuntime>> {
        let mut runtimes = lock(&self.inner.runtimes);
        if let Some(existing) = runtimes.get(workspace_id) {
            existing.touch();
            return Ok(Arc::clone(existing));
        }
        let row = self
            .inner
            .store
            .workspace(workspace_id)
            .map_err(|err| format!("workspace {workspace_id}: {err}"))?
            .ok_or_else(|| format!("workspace {workspace_id}: not found"))?;
        let workspace =
            WorkspaceRuntime::new(&row.id, &row.project_id, Path::new(&row.path), &self.inner.data_dir, Arc::downgrade(&self.inner));
        runtimes.insert(row.id.clone(), Arc::clone(&workspace));
        drop(runtimes);
        let _ = self.inner.store.touch_project(&row.project_id);
        Ok(workspace)
    }

    pub async fn runtime_for(&self, workspace_id: &str) -> Result<(Arc<WorkspaceRuntime>, Arc<Runtime>)> {
        let workspace = self.workspace(workspace_id)?;
        let runtime = workspace.runtime().await?;
        Ok((workspace, runtime))
    }

    pub fn loaded_workspaces(&self) -> Vec<Arc<WorkspaceRuntime>> {
        self.inner.runtimes()
    }

    pub fn loaded_workspace(&self, workspace_id: &str) -> Option<Arc<WorkspaceRuntime>> {
        self.inner.runtime(workspace_id)
    }

    pub async fn unload(&self, workspace_id: &str) {
        let workspace = lock(&self.inner.runtimes).remove(workspace_id);
        if let Some(workspace) = workspace {
            workspace.shutdown().await;
        }
        lock(&self.inner.subscriptions).retain(|_, binding| binding.workspace_id != workspace_id);
    }

    pub fn bind_subscription(&self, id: &str, workspace_id: &str, client: &str) {
        lock(&self.inner.subscriptions)
            .insert(id.to_owned(), SubscriptionBinding { workspace_id: workspace_id.to_owned(), client: client.to_owned() });
    }

    pub fn subscription(&self, id: &str) -> Option<SubscriptionBinding> {
        lock(&self.inner.subscriptions).get(id).cloned()
    }

    pub fn forget_subscription(&self, id: &str) {
        lock(&self.inner.subscriptions).remove(id);
    }

    fn close_client_subscriptions(&self, client: &str) {
        let bindings: Vec<(String, SubscriptionBinding)> =
            lock(&self.inner.subscriptions).iter().filter(|(_, b)| b.client == client).map(|(id, b)| (id.clone(), b.clone())).collect();
        for (id, binding) in bindings {
            if let Some(runtime) = self.inner.runtime(&binding.workspace_id).and_then(|w| w.loaded_runtime()) {
                let _ = runtime.unsubscribe_events(client, &id);
            }
            self.forget_subscription(&id);
        }
    }

    pub fn session_closed(&self, session_id: &str) {
        self.close_client_subscriptions(session_id);
        let engine = self.clone();
        let session_id = session_id.to_owned();
        tokio::spawn(async move {
            tokio::time::sleep(SESSION_LEASE_GRACE).await;
            engine.expire_session_processes(&session_id).await;
        });
    }

    pub async fn expire_session_processes(&self, session_id: &str) {
        for row in self.inner.store.session_processes(session_id).unwrap_or_default() {
            let Some(runtime) = self.inner.runtime(&row.workspace_id).and_then(|w| w.loaded_runtime()) else { continue };
            let _ = tokio::time::timeout(SESSION_STOP_TIMEOUT, runtime.stop(&row.id)).await;
            tracing::info!(process = %row.id, session = %session_id, "stopped session-scoped process");
        }
    }

    fn spawn_reaper(&self) {
        let weak = Arc::downgrade(&self.inner);
        let mut closing = self.inner.closing.subscribe();
        tokio::spawn(async move {
            let mut reap = tokio::time::interval(REAP_INTERVAL);
            let mut prune = tokio::time::interval(PRUNE_INTERVAL);
            reap.tick().await;
            loop {
                tokio::select! {
                    _ = closing.changed() => return,
                    _ = reap.tick() => {
                        let Some(inner) = weak.upgrade() else { return };
                        Engine { inner }.reap_once().await;
                    }
                    _ = prune.tick() => {
                        let Some(inner) = weak.upgrade() else { return };
                        Engine { inner }.prune_once();
                    }
                }
            }
        });
    }

    pub fn prune_once(&self) {
        let now = jiff::Timestamp::now();
        let audit_cutoff = now.as_second() - i64::try_from(AUDIT_RETENTION.as_secs()).unwrap_or(0);
        let _ = self.inner.store.prune_audit(audit_cutoff);
        let retention = i64::try_from(settings::event_retention(&self.inner.store).as_nanos()).unwrap_or(i64::MAX);
        let _ = self.inner.store.prune_events(now_nanos().saturating_sub(retention));
    }

    pub async fn reap_once(&self) {
        for id in self.inner.sessions.reap_expired(SESSION_IDLE) {
            tracing::info!(session = %id, "reaped idle session");
            let _ = self.inner.store.close_session(&id);
            self.session_closed(&id);
        }
        self.inner.sessions.forget(FORGET_SESSIONS);
        let mut busy = self.inner.sessions.count() > 0;
        for workspace in self.inner.runtimes() {
            let runtime = workspace.loaded_runtime();
            let processes = runtime.as_ref().map(|r| r.manager().list()).unwrap_or_default();
            if processes.iter().any(|p| !p.info().status.is_finished()) {
                busy = true;
            }
            if workspace.idle_for() < RUNTIME_IDLE
                || !self.inner.sessions.by_workspace(workspace.workspace_id()).is_empty()
                || !processes.is_empty()
            {
                continue;
            }
            self.unload(workspace.workspace_id()).await;
        }
        if busy {
            *lock(&self.inner.last_busy) = Instant::now();
        }
    }

    pub fn idle_longer_than(&self, duration: Duration) -> bool {
        !duration.is_zero() && lock(&self.inner.last_busy).elapsed() >= duration
    }

    pub fn idle_exit(&self) -> Option<Duration> {
        settings::idle_exit(&self.inner.store)
    }

    pub fn log_level(&self) -> tracing::Level {
        settings::log_level(&self.inner.store)
    }

    pub fn suggest_saving(&self) -> bool {
        settings::setting_bool(&self.inner.store, "suggest_saving_runs", true)
    }

    pub async fn close(&self) {
        let _ = self.inner.closing.send(true);
        self.inner.proxies.stop_all();
        let workspaces: Vec<Arc<WorkspaceRuntime>> = lock(&self.inner.runtimes).drain().map(|(_, w)| w).collect();
        for workspace in workspaces {
            workspace.shutdown().await;
        }
    }

    pub fn running_processes(&self) -> Vec<jk_proto::engine::RunningProcess> {
        let mut out = Vec::new();
        for workspace in self.inner.runtimes() {
            let Some(runtime) = workspace.loaded_runtime() else { continue };
            for process in runtime.manager().list() {
                let info = process.info();
                if !matches!(info.status, Status::Starting | Status::Running | Status::Stopping) {
                    continue;
                }
                out.push(jk_proto::engine::RunningProcess {
                    process_id: info.id,
                    app: process.spec().app.clone().unwrap_or_default(),
                    command: info.command,
                    status: info.status.as_str().to_owned(),
                    workspace_id: workspace.workspace_id().to_owned(),
                    workspace_path: workspace.path().display().to_string(),
                });
            }
        }
        out
    }

    pub async fn apply_config(&self, request: &ApplyConfig<'_>) -> Result<(i64, Vec<String>)> {
        let (layer, workspace_id) =
            if request.layer == LAYER_WORKSPACE { (LAYER_WORKSPACE, request.workspace_id) } else { (LAYER_PROJECT, "") };
        let text = if detect_format(request.text) == Format::Yaml && !request.text.trim().is_empty() {
            normalize(request.text).map_err(|errors| errors.first().map(ToString::to_string).unwrap_or_default())?.toml
        } else {
            request.text.to_owned()
        };
        if let Some(error) = validate(&text).into_iter().next() {
            return Err(error.to_string().into());
        }
        let mut jobs: Vec<(Arc<WorkspaceRuntime>, Vec<String>)> = Vec::new();
        let revision = {
            let project_lock = self.inner.project_lock(request.project_id);
            let _guard = project_lock.lock().await;
            let revision = put_config(
                &self.inner.store,
                &ConfigWrite {
                    project_id: request.project_id,
                    layer,
                    workspace_id,
                    text: &text,
                    source: request.source,
                    session_id: request.session_id,
                    message: request.message,
                },
            )?;
            for row in self.inner.store.workspaces(request.project_id).unwrap_or_default() {
                let Some(workspace) = self.inner.runtime(&row.id) else { continue };
                let old = workspace.resolved().map(|r| r.apps).unwrap_or_default();
                workspace.reload_from_store();
                if !request.restart_affected {
                    continue;
                }
                let Some(new) = workspace.resolved() else { continue };
                let mut running: BTreeMap<String, Vec<String>> = BTreeMap::new();
                for process in self.inner.store.processes(&row.id).unwrap_or_default() {
                    if let Some(app) = process.app.filter(|a| !a.is_empty()) {
                        running.entry(app).or_default().push(process.id);
                    }
                }
                let ids: Vec<String> = plan(&old, &new.apps, &running)
                    .into_iter()
                    .filter(|c| c.kind == ChangeKind::RestartRequired)
                    .flat_map(|c| c.affected)
                    .collect();
                if !ids.is_empty() {
                    jobs.push((workspace, ids));
                }
            }
            revision
        };
        let mut restarted = Vec::new();
        for (workspace, ids) in jobs {
            let Ok(runtime) = workspace.runtime().await else { continue };
            for id in ids {
                if matches!(tokio::time::timeout(SESSION_STOP_TIMEOUT, runtime.restart(&id)).await, Ok(Ok(()))) {
                    restarted.push(id);
                }
            }
        }
        Ok((revision, restarted))
    }
}

pub struct ApplyConfig<'a> {
    pub project_id: &'a str,
    pub layer: &'a str,
    pub workspace_id: &'a str,
    pub text: &'a str,
    pub source: &'a str,
    pub session_id: Option<&'a str>,
    pub message: &'a str,
    pub restart_affected: bool,
}
