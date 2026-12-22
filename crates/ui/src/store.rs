use std::collections::BTreeMap;
use std::time::Duration;

use futures::StreamExt;
use gpui::{App, AppContext, Context, Entity, EventEmitter, SharedString, Task};
use jk_client::Api;
use jk_proto::Process;
use serde_json::{Value, json};

const BACKOFF: [u64; 5] = [500, 1000, 2000, 4000, 8000];
const PROCESSES_SUB: &str = "processes";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    Connecting,
    Online,
    Offline(SharedString),
    Unauthorized,
}

#[derive(Clone, Debug, Default)]
pub struct Workspace {
    pub id: String,
    pub path: String,
}

#[derive(Clone, Debug, Default)]
pub struct Project {
    pub name: String,
    pub workspaces: Vec<Workspace>,
}

#[derive(Clone, Debug, Default)]
pub struct DaemonInfo {
    pub version: String,
    pub uptime_seconds: u64,
    pub socket: String,
    pub tcp: String,
}

pub enum StoreEvent {
    Failed(SharedString),
    Done(SharedString),
}

pub struct Store {
    pub api: Api,
    pub link: Link,
    pub processes: BTreeMap<String, Process>,
    pub projects: Vec<Project>,
    pub scope: Option<String>,
    pub daemon: DaemonInfo,
    pub sessions: usize,
    pending_project: Option<String>,
    stream: Option<Task<()>>,
}

impl EventEmitter<StoreEvent> for Store {}

pub fn text(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or_default().to_owned()
}

impl Store {
    pub fn new(api: Api, project: Option<String>, cx: &mut App) -> Entity<Self> {
        cx.new(|cx| {
            let mut store = Self {
                api,
                link: Link::Connecting,
                processes: BTreeMap::new(),
                projects: Vec::new(),
                scope: None,
                daemon: DaemonInfo::default(),
                sessions: 0,
                pending_project: project,
                stream: None,
            };
            store.connect(cx);
            store
        })
    }

    pub fn reconnect(&mut self, api: Api, cx: &mut Context<Self>) {
        self.api = api;
        self.link = Link::Connecting;
        self.connect(cx);
        cx.notify();
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        let api = self.api.clone();
        self.stream = Some(cx.spawn(async move |this, cx| {
            let mut attempt = 0usize;
            loop {
                let body = json!({"subscriptions": [{"sub": PROCESSES_SUB, "topic": "processes", "params": {"allWorkspaces": true}}]});
                let outcome: Result<(), SharedString> = match api.stream_values("jackketch.v1.RealtimeService/Connect", body).await {
                    Ok(mut stream) => {
                        let mut opened = false;
                        let mut failure = None;
                        while let Some(item) = stream.next().await {
                            match item {
                                Ok(message) => {
                                    if !opened {
                                        opened = true;
                                        attempt = 0;
                                        let refreshed = this.update(cx, |this, cx| {
                                            this.link = Link::Online;
                                            this.refresh(cx);
                                            cx.notify();
                                        });
                                        if refreshed.is_err() {
                                            return;
                                        }
                                    }
                                    if this.update(cx, |this, cx| this.apply(&message, cx)).is_err() {
                                        return;
                                    }
                                }
                                Err(err) => {
                                    failure = Some(err);
                                    break;
                                }
                            }
                        }
                        failure.map_or_else(
                            || Err(SharedString::from("the daemon closed the stream")),
                            |err| Err(SharedString::from(err.message())),
                        )
                    }
                    Err(err) if err.is_unauthorized() => {
                        let _ = this.update(cx, |this, cx| {
                            this.link = Link::Unauthorized;
                            cx.notify();
                        });
                        return;
                    }
                    Err(err) => Err(SharedString::from(err.message())),
                };
                if let Err(reason) = outcome
                    && this
                        .update(cx, |this, cx| {
                            this.link = Link::Offline(reason);
                            cx.notify();
                        })
                        .is_err()
                {
                    return;
                }
                let wait = BACKOFF[attempt.min(BACKOFF.len() - 1)];
                attempt += 1;
                cx.background_executor().timer(Duration::from_millis(wait)).await;
            }
        }));
    }

    fn apply(&mut self, message: &Value, cx: &mut Context<Self>) {
        if message.get("sub").and_then(Value::as_str) != Some(PROCESSES_SUB) {
            return;
        }
        match message.get("kind").and_then(Value::as_str) {
            Some("snapshot") => {
                self.processes.clear();
                for item in message.get("snapshot").and_then(Value::as_array).into_iter().flatten() {
                    if let Ok(process) = Api::process(item.clone()) {
                        self.processes.insert(process.id.clone(), process);
                    }
                }
            }
            Some("upsert") => {
                if let Some(Ok(process)) = message.get("process").cloned().map(Api::process) {
                    self.processes.insert(process.id.clone(), process);
                }
            }
            Some("removed") => {
                self.processes.remove(&text(message, "processId"));
            }
            Some("gap") => self.reconnect(self.api.clone(), cx),
            _ => return,
        }
        cx.notify();
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let api = self.api.clone();
        cx.spawn(async move |this, cx| {
            let projects = api.call("jackketch.v1.ProjectService/ListProjects", json!({"includeWorkspaces": true})).await;
            let health = api.call("jackketch.v1.SystemService/Health", json!({})).await;
            let sessions = api.call("jackketch.v1.SessionService/ListSessions", json!({})).await;
            let pending = this.update(cx, |this, _| this.pending_project.take()).ok().flatten();
            let resolved = match pending {
                Some(path) => {
                    api.call("jackketch.v1.ProjectService/Resolve", json!({"path": path})).await.ok().map(|r| text(&r, "workspaceId"))
                }
                None => None,
            };
            let projects = if resolved.is_some() {
                api.call("jackketch.v1.ProjectService/ListProjects", json!({"includeWorkspaces": true})).await
            } else {
                projects
            };
            let _ = this.update(cx, |this, cx| {
                if let Ok(projects) = projects {
                    this.projects = projects["projects"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|p| Project {
                            name: text(p, "name"),
                            workspaces: p["workspaces"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .map(|w| Workspace { id: text(w, "id"), path: text(w, "path") })
                                .collect(),
                        })
                        .collect();
                    this.projects.sort_by_key(|p| p.name.to_lowercase());
                }
                if let Ok(health) = health {
                    this.daemon = DaemonInfo {
                        version: text(&health, "version"),
                        uptime_seconds: health["uptimeSeconds"].as_u64().unwrap_or_default(),
                        socket: text(&health, "socketPath"),
                        tcp: text(&health, "tcpAddr"),
                    };
                }
                if let Some(workspace) = resolved.filter(|w| !w.is_empty()) {
                    this.scope = Some(workspace);
                }
                if let Ok(sessions) = sessions {
                    this.sessions = sessions["sessions"]
                        .as_array()
                        .map_or(0, |s| s.iter().filter(|x| x["closedAt"].is_null() || x["closedAt"] == 0).count());
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn set_scope(&mut self, scope: Option<String>, cx: &mut Context<Self>) {
        self.scope = scope;
        cx.notify();
    }

    pub fn scoped(&self) -> Vec<&Process> {
        let mut list: Vec<&Process> =
            self.processes.values().filter(|p| self.scope.as_ref().is_none_or(|ws| &p.workspace_id == ws)).collect();
        list.sort_by(|a, b| {
            b.status.is_live().cmp(&a.status.is_live()).then_with(|| a.display_name().cmp(b.display_name())).then_with(|| a.id.cmp(&b.id))
        });
        list
    }

    pub fn workspace(&self, id: &str) -> Option<(&Project, &Workspace)> {
        self.projects.iter().find_map(|p| p.workspaces.iter().find(|w| w.id == id).map(|w| (p, w)))
    }

    pub fn scope_label(&self) -> SharedString {
        match self.scope.as_deref().and_then(|id| self.workspace(id)) {
            Some((project, _)) => project.name.clone().into(),
            None => "All projects".into(),
        }
    }

    pub fn act(&mut self, method: &'static str, body: Value, done: impl Into<SharedString>, cx: &mut Context<Self>) {
        let api = self.api.clone();
        let done = done.into();
        cx.spawn(async move |this, cx| {
            let result = api.call(method, body).await;
            let _ = this.update(cx, |_, cx| match result {
                Ok(_) => cx.emit(StoreEvent::Done(done)),
                Err(err) => cx.emit(StoreEvent::Failed(err.message().into())),
            });
        })
        .detach();
    }
}
