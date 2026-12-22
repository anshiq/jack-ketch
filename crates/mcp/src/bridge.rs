use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use jk_link::{Client, Control, HARNESS_HEADER, LinkError, SESSION_HEADER};
use serde_json::{Value, json};
use tokio::sync::Notify;

pub const UNBOUND_HINT: &str =
    "no project is bound to this session; pass workspace=\"/absolute/path/to/project\" or call set_workspace first";
const HEARTBEAT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scope {
    pub workspace_id: String,
    pub project_id: String,
    pub path: String,
}

pub struct Bridge {
    control: Control,
    client: Client,
    bound: RwLock<Option<Scope>>,
    session: RwLock<String>,
    harness: RwLock<String>,
    cache: Mutex<HashMap<String, Scope>>,
    stop: Notify,
}

fn read<T: Clone>(lock: &RwLock<T>) -> T {
    lock.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

fn write<T>(lock: &RwLock<T>, value: T) {
    *lock.write().unwrap_or_else(std::sync::PoisonError::into_inner) = value;
}

pub fn default_workspace_path() -> Option<String> {
    for key in ["JACK_KETCH_PROJECT", "CLAUDE_PROJECT_DIR"] {
        if let Ok(value) = std::env::var(key)
            && Path::new(&value).is_absolute()
        {
            return Some(value);
        }
    }
    let cwd = std::env::current_dir().ok()?;
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    if cwd.parent().is_none() || home.is_some_and(|h| h == cwd) {
        return None;
    }
    Some(cwd.display().to_string())
}

impl Bridge {
    pub async fn connect(control: Control, workspace: Option<String>, harness: String, agent: &str) -> Result<Arc<Self>, String> {
        control.ensure().await.map_err(|err| err.to_string())?;
        let client = control.client(agent);
        client
            .call_within("SystemService/GetVersion", json!({}), Duration::from_secs(10))
            .await
            .map_err(|err| format!("bridge: daemon handshake: {err}"))?;
        let bridge = Arc::new(Self {
            control,
            client,
            bound: RwLock::new(None),
            session: RwLock::default(),
            harness: RwLock::new(harness),
            cache: Mutex::default(),
            stop: Notify::new(),
        });
        let explicit = workspace.is_some();
        if let Some(path) = workspace.or_else(default_workspace_path)
            && let Err(err) = bridge.bind(&path).await
        {
            if explicit {
                return Err(err);
            }
            tracing::warn!(%path, %err, "bridge: could not bind the default workspace; starting unbound");
        }
        bridge.register().await?;
        let beating = Arc::clone(&bridge);
        tokio::spawn(async move { beating.heartbeat().await });
        Ok(bridge)
    }

    async fn register(&self) -> Result<(), String> {
        let harness = read(&self.harness);
        let workspace = self.scope().map(|s| s.workspace_id).unwrap_or_default();
        let body = json!({"kind": "mcp", "harness": harness, "clientPid": std::process::id(), "workspaceId": workspace});
        let reply = self.client.call("SessionService/Register", body).await.map_err(|err| format!("bridge: register session: {err}"))?;
        let session = reply["sessionId"].as_str().unwrap_or_default().to_owned();
        self.client.set_header(SESSION_HEADER, &session);
        self.client.set_header(HARNESS_HEADER, &harness);
        write(&self.session, session);
        Ok(())
    }

    async fn heartbeat(self: Arc<Self>) {
        let mut ticker = tokio::time::interval(HEARTBEAT);
        ticker.tick().await;
        loop {
            tokio::select! {
                () = self.stop.notified() => return,
                _ = ticker.tick() => {
                    let session = self.session();
                    if let Err(err) = self.client.call_within("SessionService/Ping", json!({"sessionId": session}), Duration::from_secs(10)).await {
                        let text = err.to_string();
                        if (text.contains("not found") || text.contains("closed") || err.is_unreachable())
                            && let Err(err) = self.reconnect(err.is_unreachable()).await
                        {
                            tracing::warn!(%err, "bridge: re-register failed");
                        }
                    }
                }
            }
        }
    }

    async fn reconnect(&self, respawn: bool) -> Result<(), String> {
        if respawn {
            self.control.ensure().await.map_err(|err| err.to_string())?;
        }
        self.register().await
    }

    pub fn session(&self) -> String {
        read(&self.session)
    }

    pub fn harness(&self) -> String {
        read(&self.harness)
    }

    pub fn scope(&self) -> Option<Scope> {
        read(&self.bound)
    }

    pub async fn call_within(&self, method: &str, body: Value, timeout: Duration) -> Result<Value, LinkError> {
        match self.client.call_within(method, body.clone(), timeout).await {
            Err(err) if err.is_unreachable() => {
                self.reconnect(true)
                    .await
                    .map_err(|reason| LinkError::Unreachable { socket: self.control.socket().display().to_string(), reason })?;
                self.client.call_within(method, body, timeout).await
            }
            other => other,
        }
    }

    pub async fn call(&self, method: &str, body: Value) -> Result<Value, String> {
        self.call_within(method, body, Duration::from_secs(30)).await.map_err(|err| err.to_string())
    }

    pub async fn call_for(&self, method: &str, body: Value, timeout: Duration) -> Result<Value, String> {
        self.call_within(method, body, timeout).await.map_err(|err| err.to_string())
    }

    pub async fn resolve(&self, path_or_id: &str) -> Result<Scope, String> {
        if let Some(found) = self.cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(path_or_id) {
            return Ok(found.clone());
        }
        let scope = if path_or_id.starts_with("ws_") {
            self.lookup_workspace(path_or_id).await?
        } else {
            let path = Path::new(path_or_id);
            if !path.is_absolute() {
                return Err(format!("workspace must be an absolute path, got {path_or_id:?}"));
            }
            if !path.is_dir() {
                return Err(format!("workspace {path_or_id:?} is not a directory"));
            }
            let reply = self
                .call("ProjectService/Resolve", json!({"path": path_or_id}))
                .await
                .map_err(|err| format!("resolve {path_or_id}: {err}"))?;
            Scope {
                workspace_id: reply["workspaceId"].as_str().unwrap_or_default().to_owned(),
                project_id: reply["projectId"].as_str().unwrap_or_default().to_owned(),
                path: reply["workspacePath"].as_str().filter(|p| !p.is_empty()).unwrap_or(path_or_id).to_owned(),
            }
        };
        self.cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(path_or_id.to_owned(), scope.clone());
        Ok(scope)
    }

    async fn lookup_workspace(&self, id: &str) -> Result<Scope, String> {
        let reply = self.call("ProjectService/ListProjects", json!({"includeWorkspaces": true})).await?;
        for project in reply["projects"].as_array().into_iter().flatten() {
            for workspace in project["workspaces"].as_array().into_iter().flatten() {
                if workspace["id"] == id {
                    return Ok(Scope {
                        workspace_id: id.to_owned(),
                        project_id: project["id"].as_str().unwrap_or_default().to_owned(),
                        path: workspace["path"].as_str().unwrap_or_default().to_owned(),
                    });
                }
            }
        }
        Err(format!("unknown workspace {id:?}"))
    }

    async fn bind(&self, path_or_id: &str) -> Result<Scope, String> {
        let scope = self.resolve(path_or_id).await?;
        write(&self.bound, Some(scope.clone()));
        Ok(scope)
    }

    pub async fn set_workspace(&self, path_or_id: &str) -> Result<Scope, String> {
        let scope = self.bind(path_or_id).await?;
        let _ = self.call("SessionService/Update", json!({"sessionId": self.session(), "workspaceId": scope.workspace_id})).await;
        Ok(scope)
    }

    pub async fn update_client(&self, harness: Option<&str>, name: &str, version: &str) {
        if let Some(harness) = harness {
            write(&self.harness, harness.to_owned());
            self.client.set_header(HARNESS_HEADER, harness);
        }
        let body =
            json!({"sessionId": self.session(), "harness": harness.unwrap_or_default(), "harnessVersion": version, "clientName": name});
        let _ = self.call("SessionService/Update", body).await;
    }

    pub async fn close(&self) {
        self.stop.notify_waiters();
        let _ = self.client.call_within("SessionService/Close", json!({"sessionId": self.session()}), Duration::from_secs(2)).await;
    }
}
