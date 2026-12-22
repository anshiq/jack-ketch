use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use jk_config::{App, Resolved, expand_port_templates, plan, resolve};
use jk_events::EventKind;
use jk_proto::api::StartRequest;
use jk_runtime::{Auditor, Loaded, Runtime};
use jk_store::{NewAudit, NewEvent, Store};
use jk_supervisor::Status;
use serde_json::{Value, json};
use tokio::task::JoinHandle;

use crate::config_sync::{LAYER_PROJECT, LAYER_WORKSPACE, ensure_config, stored_text};
use crate::engine::Inner;
use crate::watch::WatchSet;

const RESTART_TIMEOUT: Duration = Duration::from_secs(30);

struct StoreAuditor {
    store: Arc<Store>,
    project_id: String,
    workspace_id: String,
}

impl Auditor for StoreAuditor {
    fn record(&self, tool: &str, args: Value, result: &str, caller: &str) {
        let args = (!args.is_null()).then(|| args.to_string());
        let _ = self.store.append_audit(&NewAudit {
            session_id: None,
            harness: Some(caller).filter(|c| !c.is_empty()),
            project_id: Some(&self.project_id),
            workspace_id: Some(&self.workspace_id),
            action: tool,
            args: args.as_deref(),
            result,
            duration_ms: 0,
        });
    }
}

#[derive(Default)]
struct State {
    runtime: Option<Arc<Runtime>>,
    resolved: Option<Resolved>,
    stale: HashSet<String>,
    tasks: Vec<JoinHandle<()>>,
}

pub struct WorkspaceRuntime {
    workspace_id: String,
    project_id: String,
    path: PathBuf,
    state_dir: PathBuf,
    engine: Weak<Inner>,
    state: Mutex<State>,
    last_used: Mutex<Instant>,
    loading: tokio::sync::Mutex<()>,
    pub(crate) watch: WatchSet,
}

fn restartable(status: Status, include_exited: bool) -> bool {
    match status {
        Status::Running | Status::Starting => true,
        Status::Exited | Status::Failed | Status::Crashed => include_exited,
        _ => false,
    }
}

impl WorkspaceRuntime {
    pub(crate) fn new(workspace_id: &str, project_id: &str, path: &Path, data_dir: &Path, engine: Weak<Inner>) -> Arc<Self> {
        Arc::new(Self {
            workspace_id: workspace_id.to_owned(),
            project_id: project_id.to_owned(),
            path: path.to_path_buf(),
            state_dir: data_dir.join("logs").join(workspace_id).join("state"),
            engine,
            state: Mutex::new(State::default()),
            last_used: Mutex::new(Instant::now()),
            loading: tokio::sync::Mutex::new(()),
            watch: WatchSet::default(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn workspace_id(&self) -> &str {
        &self.workspace_id
    }

    pub fn project_id(&self) -> &str {
        &self.project_id
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn engine(&self) -> Option<Arc<Inner>> {
        self.engine.upgrade()
    }

    pub fn touch(&self) {
        *self.last_used.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Instant::now();
    }

    pub fn idle_for(&self) -> Duration {
        self.last_used.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).elapsed()
    }

    pub fn loaded_runtime(&self) -> Option<Arc<Runtime>> {
        self.lock().runtime.clone()
    }

    pub fn resolved(&self) -> Option<Resolved> {
        self.lock().resolved.clone()
    }

    pub fn is_stale(&self, app: &str) -> bool {
        self.lock().stale.contains(app)
    }

    pub fn mark_stale(&self, apps: &[String]) {
        self.lock().stale.extend(apps.iter().cloned());
    }

    pub fn clear_stale(&self, app: &str) {
        self.lock().stale.remove(app);
    }

    pub fn watched_dirs(&self) -> BTreeMap<String, Vec<String>> {
        self.watch.watched()
    }

    pub(crate) fn add_task(&self, task: JoinHandle<()>) {
        self.lock().tasks.push(task);
    }

    fn store(&self) -> Option<Arc<Store>> {
        self.engine().map(|engine| Arc::clone(&engine.store))
    }

    fn resolve_from_store(&self) -> Result<Resolved, String> {
        let store = self.store().ok_or("the engine is shutting down")?;
        let project = stored_text(&store, &self.project_id, LAYER_PROJECT, "");
        let overlay = stored_text(&store, &self.project_id, LAYER_WORKSPACE, &self.workspace_id);
        let some = |text: &str| Some(text.to_owned()).filter(|t| !t.trim().is_empty());
        let (project, overlay) = (some(&project), some(&overlay));
        resolve(project.as_deref(), overlay.as_deref())
            .map_err(|errors| errors.first().map(ToString::to_string).unwrap_or_else(|| "invalid config".into()))
    }

    fn expand_ports(&self, resolved: &mut Resolved) {
        let Some(engine) = self.engine() else { return };
        for (name, app) in &mut resolved.apps {
            let defaults: BTreeMap<String, u16> =
                app.ports.iter().flatten().map(|(port, decl)| (port.clone(), decl.default.unwrap_or(0))).collect();
            let result = app.expand_env(|list| {
                expand_port_templates(list, |port| engine.allocate_port(&self.workspace_id, port, defaults.get(port).copied().unwrap_or(0)))
            });
            if let Err(err) = result {
                tracing::warn!(app = %name, %err, "port templating failed; leaving raw");
            }
        }
    }

    fn loaded(&self, resolved: &Resolved) -> Loaded {
        Loaded {
            apps: resolved.apps.clone(),
            runtime: resolved.runtime.clone(),
            project_dir: self.path.clone(),
            state_dir: self.state_dir.clone(),
        }
    }

    pub async fn runtime(self: &Arc<Self>) -> Result<Arc<Runtime>, String> {
        if let Some(runtime) = self.loaded_runtime() {
            self.touch();
            return Ok(runtime);
        }
        let _loading = self.loading.lock().await;
        if let Some(runtime) = self.loaded_runtime() {
            return Ok(runtime);
        }
        let engine = self.engine().ok_or("the engine is shutting down")?;
        let store = Arc::clone(&engine.store);
        let project_id = self.project_id.clone();
        let path = self.path.clone();
        let lock = engine.project_lock(&project_id);
        {
            let _guard = lock.lock().await;
            let _ = tokio::task::spawn_blocking(move || ensure_config(&store, &project_id, &path)).await;
        }
        let mut resolved = self.resolve_from_store()?;
        self.expand_ports(&mut resolved);
        let runtime = Arc::new(Runtime::new(self.loaded(&resolved)));
        runtime.set_credentials(engine.credentials.scope(&self.project_id));
        let owner_engine = Arc::downgrade(&engine);
        runtime.set_port_owner(Arc::new(move |port| owner_engine.upgrade().map(|engine| engine.port_owner(port)).unwrap_or_default()));
        let guard_engine = Arc::downgrade(&engine);
        let workspace_id = self.workspace_id.clone();
        runtime.set_start_guard(Arc::new(move |spec| {
            let Some(engine) = guard_engine.upgrade() else { return Ok(()) };
            match engine.running_duplicate(&workspace_id, &spec.command, &spec.args, &spec.workdir) {
                None => Ok(()),
                Some(owner) => Err(format!(
                    "failed_precondition: {} is already running in {owner} with the same command and workdir; stop it first or merge the duplicate projects",
                    spec.command
                )),
            }
        }));
        runtime.set_auditor(Arc::new(StoreAuditor {
            store: Arc::clone(&engine.store),
            project_id: self.project_id.clone(),
            workspace_id: self.workspace_id.clone(),
        }));
        {
            let mut state = self.lock();
            state.runtime = Some(Arc::clone(&runtime));
            state.resolved = Some(resolved.clone());
        }
        self.touch();
        engine.runtime_loaded(self, &runtime, &resolved);
        self.autostart(&runtime, &resolved);
        crate::watch::sync(self);
        Ok(runtime)
    }

    fn autostart(&self, runtime: &Arc<Runtime>, resolved: &Resolved) {
        let names: Vec<String> = resolved.apps.iter().filter(|(_, app)| app.autostart).map(|(name, _)| name.clone()).collect();
        if names.is_empty() || !runtime.list().processes.is_empty() {
            return;
        }
        let runtime = Arc::clone(runtime);
        tokio::spawn(async move {
            for name in names {
                if let Err(err) = runtime.start(StartRequest { app: name.clone(), ..StartRequest::default() }, false).await {
                    tracing::warn!(app = %name, %err, "autostart failed");
                }
            }
        });
    }

    pub(crate) fn reload_from_store(self: &Arc<Self>) -> Vec<String> {
        let mut resolved = match self.resolve_from_store() {
            Ok(resolved) => resolved,
            Err(err) => {
                tracing::warn!(workspace = %self.workspace_id, %err, "config reload failed; keeping the last good config");
                return Vec::new();
            }
        };
        self.expand_ports(&mut resolved);
        let mut restart = Vec::new();
        let runtime = {
            let mut state = self.lock();
            let old = state.resolved.as_ref().map(|r| r.apps.clone()).unwrap_or_default();
            for change in plan(&old, &resolved.apps, &BTreeMap::new()) {
                if change.kind == jk_config::ChangeKind::RestartRequired {
                    state.stale.insert(change.app.clone());
                    if resolved.apps.get(&change.app).is_some_and(|app| app.reload() == "restart") {
                        restart.push(change.app.clone());
                    }
                }
            }
            state.resolved = Some(resolved.clone());
            state.runtime.clone()
        };
        self.touch();
        let Some(runtime) = runtime else { return Vec::new() };
        runtime.reload(self.loaded(&resolved));
        crate::watch::sync(self);
        for app in &restart {
            let workspace = Arc::clone(self);
            let app = app.clone();
            tokio::spawn(async move {
                workspace.restart_app(&app, false, "config", serde_json::Map::new()).await;
            });
        }
        restart
    }

    pub fn emit(&self, kind: EventKind, process_id: &str, payload: Value) {
        if let Some(runtime) = self.loaded_runtime() {
            runtime.manager().events().publish(kind, process_id, None, payload);
            return;
        }
        if let Some(store) = self.store() {
            let payload = payload.to_string();
            let _ = store.append_event(&NewEvent {
                ts: jiff::Timestamp::now().as_nanosecond().try_into().unwrap_or(i64::MAX),
                kind: kind.as_str(),
                project_id: Some(&self.project_id),
                workspace_id: Some(&self.workspace_id),
                process_id: Some(process_id),
                instance_id: None,
                session_id: None,
                payload: Some(&payload),
            });
        }
    }

    pub async fn restart_app(&self, app: &str, include_exited: bool, reason: &str, extra: serde_json::Map<String, Value>) -> usize {
        let Some(runtime) = self.loaded_runtime() else { return 0 };
        let mut restarted = 0;
        for process in runtime.list().processes.into_iter().filter(|p| p.app == app) {
            let status = runtime.manager().get(&process.process_id).map(|p| p.info().status);
            if !status.is_some_and(|status| restartable(status, include_exited)) {
                continue;
            }
            let outcome = tokio::time::timeout(RESTART_TIMEOUT, runtime.restart(&process.process_id)).await;
            let error = match outcome {
                Ok(Ok(())) => None,
                Ok(Err(err)) => Some(err.to_string()),
                Err(_) => Some(format!("restart timed out after {}s", RESTART_TIMEOUT.as_secs())),
            };
            let mut payload = serde_json::Map::from_iter([("app".to_owned(), json!(app)), ("reason".to_owned(), json!(reason))]);
            payload.extend(extra.clone());
            match &error {
                Some(err) => {
                    payload.insert("error".into(), json!(err));
                    tracing::warn!(app, process_id = %process.process_id, reason, %err, "automatic restart failed");
                }
                None => restarted += 1,
            }
            self.emit(EventKind::AutoRestarted, &process.process_id, Value::Object(payload));
            runtime.record_audit(
                "auto_restart",
                json!({"process_id": process.process_id, "app": app, "reason": reason}),
                error.as_deref().unwrap_or("ok"),
                "daemon",
            );
        }
        if restarted > 0 {
            self.clear_stale(app);
        }
        restarted
    }

    pub(crate) async fn shutdown(&self) {
        self.watch.stop_all();
        let (runtime, tasks) = {
            let mut state = self.lock();
            state.resolved = None;
            (state.runtime.take(), std::mem::take(&mut state.tasks))
        };
        for task in tasks {
            task.abort();
        }
        if let Some(runtime) = runtime
            && let Err(err) = runtime.shutdown().await
        {
            tracing::warn!(workspace = %self.workspace_id, %err, "runtime shutdown");
        }
    }

    pub fn app(&self, name: &str) -> Option<App> {
        self.lock().resolved.as_ref().and_then(|r| r.apps.get(name).cloned())
    }
}
