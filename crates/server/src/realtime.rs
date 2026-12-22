use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use jk_events::EventKind;
use jk_proto::api::GetLogsRequest;
use jk_runtime::Runtime;
use jk_store::{AuditRow, Change, EventQuery, EventRow};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;

use crate::http::{ApiError, ApiResult, Body, Ctx, Emitter, decode, stream};
use crate::process::{find_process, process_info, snapshot, usage_of};
use crate::server::Server;

const SUB_QUEUE: usize = 1024;
const FLUSH: Duration = Duration::from_millis(100);
const RESYNC: Duration = Duration::from_secs(5);

pub type TopicResult = Result<(), String>;

fn text(params: &Value, key: &str) -> String {
    params.get(key).and_then(Value::as_str).unwrap_or_default().to_owned()
}

fn boolean(params: &Value, key: &str) -> bool {
    params.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn integer(params: &Value, key: &str) -> i64 {
    match params.get(key) {
        Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)).unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

fn strings(params: &Value, key: &str) -> Vec<String> {
    match params.get(key) {
        Some(Value::Array(items)) => items.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect(),
        Some(Value::String(s)) if !s.is_empty() => vec![s.clone()],
        _ => Vec::new(),
    }
}

pub fn event_payload(raw: Option<&str>) -> Value {
    match raw.filter(|r| !r.is_empty()) {
        None => json!({}),
        Some(raw) => serde_json::from_str(raw).unwrap_or_else(|_| json!({"message": raw})),
    }
}

pub fn event_json(row: &EventRow) -> Value {
    json!({
        "id": row.id, "ts": row.ts, "type": row.kind,
        "projectId": row.project_id.clone().unwrap_or_default(), "workspaceId": row.workspace_id.clone().unwrap_or_default(),
        "processId": row.process_id.clone().unwrap_or_default(), "instanceId": row.instance_id.clone().unwrap_or_default(),
        "sessionId": row.session_id.clone().unwrap_or_default(), "payload": event_payload(row.payload.as_deref()),
        "cursor": row.id.to_string(),
    })
}

pub fn audit_json(row: &AuditRow) -> Value {
    json!({
        "id": row.id, "ts": row.ts, "sessionId": row.session_id.clone().unwrap_or_default(), "harness": row.harness.clone().unwrap_or_default(),
        "projectId": row.project_id.clone().unwrap_or_default(), "workspaceId": row.workspace_id.clone().unwrap_or_default(),
        "action": row.action, "args": row.args.clone().unwrap_or_default(), "result": row.result, "durationMs": row.duration_ms,
    })
}

pub fn session_json(session: &jk_engine::Session) -> Value {
    let mut out = json!({
        "id": session.id, "kind": session.kind.as_str(), "harness": session.harness,
        "harnessVersion": session.harness_version, "clientName": session.client_name,
        "clientPid": session.client_pid.unwrap_or(0), "workspaceId": session.workspace_id,
        "startedAt": session.started_at.as_second(), "lastSeenAt": session.last_seen_at.as_second(),
    });
    if let Some(closed) = session.closed_at {
        out["closedAt"] = json!(closed.as_second());
    }
    out
}

pub fn allowed(kind: &str, process: &str, types: &[String], processes: &[String]) -> bool {
    (types.is_empty() || types.iter().any(|t| t == kind)) && (processes.is_empty() || processes.iter().any(|p| p == process))
}

pub fn revision_json(revision: &jk_store::ConfigRevision) -> Value {
    json!({
        "id": revision.id, "layer": revision.layer, "sha256": revision.sha256,
        "valid": revision.valid, "source": revision.source, "sessionId": revision.session_id.clone().unwrap_or_default(),
        "message": revision.message.clone().unwrap_or_default(), "createdAt": revision.created_at,
    })
}

pub fn pending_proposal(server: &Server, project_id: &str) -> Value {
    server
        .engine
        .store()
        .config_sync(project_id)
        .ok()
        .and_then(|sync| sync.proposal_json)
        .filter(|json| !json.is_empty())
        .and_then(|json| serde_json::from_str::<Value>(&json).ok())
        .unwrap_or(Value::Null)
}

fn closed() -> String {
    "stream closed".into()
}

async fn send(emit: &Emitter, value: Value) -> TopicResult {
    emit.emit(value).await.map_err(|_| closed())
}

fn proc_sig(info: &Value) -> String {
    json!([
        info["status"],
        info["pid"],
        info["health"],
        info["restarts"],
        info["instanceId"],
        info["exitCode"],
        info["ports"],
        info["stale"]
    ])
    .to_string()
}

fn live(status: &str) -> bool {
    matches!(status, "running" | "ready" | "starting")
}

struct Sent {
    sig: String,
    status: String,
    workspace: String,
}

struct Watched {
    runtime: Arc<Runtime>,
    task: JoinHandle<()>,
}

pub async fn topic_processes(server: Arc<Server>, params: Value, emit: Emitter) -> TopicResult {
    let workspace_id = text(&params, "workspaceId");
    let all = boolean(&params, "allWorkspaces") || workspace_id.is_empty();
    let snap = snapshot(&server, &workspace_id, all).await;
    let mut sent: HashMap<String, Sent> = HashMap::new();
    for item in &snap {
        if item["loaded"] == json!(true)
            && let Some(id) = item["processId"].as_str()
        {
            sent.insert(
                id.to_owned(),
                Sent {
                    sig: proc_sig(item),
                    status: item["status"].as_str().unwrap_or_default().to_owned(),
                    workspace: item["workspaceId"].as_str().unwrap_or_default().to_owned(),
                },
            );
        }
    }
    send(&emit, json!({"kind": "snapshot", "snapshot": snap})).await?;
    let (events_tx, mut events_rx) = mpsc::channel::<(String, jk_events::Event)>(SUB_QUEUE);
    let mut watched: HashMap<String, Watched> = HashMap::new();
    let mut loaded = server.engine.subscribe_loaded();
    let watch = |workspace_id: &str, watched: &mut HashMap<String, Watched>| {
        let Some(runtime) = server.engine.loaded_workspace(workspace_id).and_then(|w| w.loaded_runtime()) else { return };
        if watched.get(workspace_id).is_some_and(|w| Arc::ptr_eq(&w.runtime, &runtime)) {
            return;
        }
        if let Some(old) = watched.remove(workspace_id) {
            old.task.abort();
        }
        let mut receiver = runtime.manager().events().subscribe();
        let tx = events_tx.clone();
        let key = workspace_id.to_owned();
        let task = tokio::spawn(async move {
            loop {
                match receiver.recv().await {
                    Ok(event) => {
                        if tx.send((key.clone(), event)).await.is_err() {
                            return;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
        });
        watched.insert(workspace_id.to_owned(), Watched { runtime, task });
    };
    let discover = |watched: &mut HashMap<String, Watched>| {
        if all {
            for workspace in server.engine.loaded_workspaces() {
                watch(workspace.workspace_id(), watched);
            }
        } else {
            watch(&workspace_id, watched);
        }
    };
    discover(&mut watched);
    let mut pending: BTreeMap<String, Value> = BTreeMap::new();
    let mut flush = tokio::time::interval(FLUSH);
    let mut resync = tokio::time::interval(RESYNC);
    resync.tick().await;
    let result = loop {
        tokio::select! {
            () = emit.closed() => break Ok(()),
            loaded_id = loaded.recv() => {
                if let Ok(id) = loaded_id && (all || id == workspace_id) {
                    watch(&id, &mut watched);
                }
            }
            Some((ws, event)) = events_rx.recv() => {
                if event.kind == EventKind::Removed {
                    pending.remove(&event.process_id);
                    sent.remove(&event.process_id);
                    if let Err(err) = send(&emit, json!({"kind": "removed", "processId": event.process_id})).await {
                        break Err(err);
                    }
                    continue;
                }
                let Some(workspace) = server.engine.loaded_workspace(&ws) else { continue };
                let Some(runtime) = workspace.loaded_runtime() else { continue };
                let Ok(status) = runtime.status(&event.process_id) else { continue };
                let info = process_info(&server, &workspace, &status);
                pending.insert(event.process_id.clone(), json!({"kind": "upsert", "event": event.kind.as_str(), "processId": event.process_id, "process": info}));
            }
            _ = flush.tick() => {
                let mut failed = None;
                for (id, message) in std::mem::take(&mut pending) {
                    let info = &message["process"];
                    sent.insert(id, Sent { sig: proc_sig(info), status: info["status"].as_str().unwrap_or_default().to_owned(), workspace: info["workspaceId"].as_str().unwrap_or_default().to_owned() });
                    if let Err(err) = send(&emit, message).await {
                        failed = Some(err);
                        break;
                    }
                }
                if let Some(err) = failed {
                    break Err(err);
                }
            }
            _ = resync.tick() => {
                discover(&mut watched);
                let mut messages = Vec::new();
                for (ws, entry) in &watched {
                    let Some(workspace) = server.engine.loaded_workspace(ws) else { continue };
                    let mut present = HashSet::new();
                    for process in entry.runtime.manager().list() {
                        present.insert(process.id().to_owned());
                        let Ok(status) = entry.runtime.status(process.id()) else { continue };
                        if let Some(previous) = sent.get(process.id())
                            && !live(&status.status)
                            && previous.status == status.status
                        {
                            continue;
                        }
                        let info = process_info(&server, &workspace, &status);
                        if sent.get(process.id()).is_some_and(|p| p.sig == proc_sig(&info)) {
                            continue;
                        }
                        sent.insert(process.id().to_owned(), Sent { sig: proc_sig(&info), status: status.status.clone(), workspace: ws.clone() });
                        messages.push(json!({"kind": "upsert", "event": "reconcile", "processId": process.id(), "process": info}));
                    }
                    let gone: Vec<String> = sent.iter().filter(|(id, s)| &s.workspace == ws && !present.contains(*id)).map(|(id, _)| id.clone()).collect();
                    for id in gone {
                        sent.remove(&id);
                        messages.push(json!({"kind": "removed", "processId": id}));
                    }
                }
                let mut failed = None;
                for message in messages {
                    if let Err(err) = send(&emit, message).await {
                        failed = Some(err);
                        break;
                    }
                }
                if let Some(err) = failed {
                    break Err(err);
                }
            }
        }
    };
    for (_, entry) in watched {
        entry.task.abort();
    }
    result
}

pub async fn topic_events(server: Arc<Server>, params: Value, emit: Emitter) -> TopicResult {
    let workspace_id = text(&params, "workspaceId");
    let types = strings(&params, "types");
    let processes = strings(&params, "processIds");
    let since = integer(&params, "since");
    let tail = usize::try_from(integer(&params, "tail")).unwrap_or(0);
    let store = server.engine.store();
    let mut watcher = store.watch();
    let mut last = since;
    let ws_filter = Some(workspace_id.clone()).filter(|w| !w.is_empty());
    let backfill = if since == 0 && tail > 0 {
        let mut rows = store
            .query_events(&EventQuery {
                workspace_id: ws_filter.clone(),
                kinds: types.clone(),
                limit: tail,
                descending: true,
                ..EventQuery::default()
            })
            .unwrap_or_default();
        rows.reverse();
        rows
    } else if since > 0 {
        store
            .query_events(&EventQuery {
                workspace_id: ws_filter.clone(),
                since,
                kinds: types.clone(),
                limit: 2000,
                ..EventQuery::default()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    for row in backfill {
        if allowed(&row.kind, row.process_id.as_deref().unwrap_or(""), &types, &processes) {
            let mut frame = event_json(&row);
            frame["kind"] = json!("event");
            send(&emit, frame).await?;
            last = last.max(row.id);
        }
    }
    loop {
        tokio::select! {
            () = emit.closed() => return Ok(()),
            change = watcher.recv() => match change {
                Ok(Change::Event(row)) => {
                    if row.id <= last || ws_filter.as_ref().is_some_and(|w| row.workspace_id.as_ref() != Some(w)) || !allowed(&row.kind, row.process_id.as_deref().unwrap_or(""), &types, &processes) {
                        continue;
                    }
                    last = row.id;
                    let mut frame = event_json(&row);
                    frame["kind"] = json!("event");
                    send(&emit, frame).await?;
                }
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return Ok(()),
            }
        }
    }
}

pub async fn topic_audit(server: Arc<Server>, params: Value, emit: Emitter) -> TopicResult {
    let workspace_id = text(&params, "workspaceId");
    let mut last = integer(&params, "since");
    let store = server.engine.store();
    let mut watcher = store.watch();
    let filter = Some(workspace_id.as_str()).filter(|w| !w.is_empty());
    let frame = |row: &AuditRow| {
        let mut value = audit_json(row);
        value["kind"] = json!("entry");
        value["cursor"] = json!(row.id.to_string());
        value
    };
    if last > 0 {
        for row in store.audit_after(filter, last, 500).unwrap_or_default() {
            last = last.max(row.id);
            send(&emit, frame(&row)).await?;
        }
    }
    loop {
        tokio::select! {
            () = emit.closed() => return Ok(()),
            change = watcher.recv() => match change {
                Ok(Change::Audit(row)) => {
                    if row.id <= last || filter.is_some_and(|w| row.workspace_id.as_deref() != Some(w)) {
                        continue;
                    }
                    last = row.id;
                    send(&emit, frame(&row)).await?;
                }
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return Ok(()),
            }
        }
    }
}

pub async fn topic_sessions(server: Arc<Server>, _params: Value, emit: Emitter) -> TopicResult {
    let snapshot: Vec<Value> = server.engine.sessions().list().iter().map(session_json).collect();
    let mut watcher = server.engine.store().watch();
    send(&emit, json!({"kind": "snapshot", "sessions": snapshot})).await?;
    loop {
        tokio::select! {
            () = emit.closed() => return Ok(()),
            change = watcher.recv() => match change {
                Ok(Change::Session { session_id, closed: true }) => send(&emit, json!({"kind": "closed", "sessionId": session_id})).await?,
                Ok(Change::Session { session_id, closed: false }) => {
                    if let Some(session) = server.engine.sessions().get(&session_id) {
                        send(&emit, json!({"kind": "upsert", "session": session_json(&session)})).await?;
                    }
                }
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return Ok(()),
            }
        }
    }
}

pub async fn topic_config(server: Arc<Server>, params: Value, emit: Emitter) -> TopicResult {
    let project_id = text(&params, "projectId");
    if project_id.is_empty() {
        return Err("invalid_argument: projectId required".into());
    }
    let mut last = integer(&params, "since");
    let store = server.engine.store();
    let mut watcher = store.watch();
    let emit_revisions = |last: &mut i64| {
        let mut out = Vec::new();
        let mut revisions = store.revisions(&project_id, None, 50).unwrap_or_default();
        revisions.reverse();
        for revision in revisions {
            if revision.id <= *last {
                continue;
            }
            *last = revision.id;
            let kind = if revision.valid { "revision" } else { "invalid" };
            out.push(json!({"kind": kind, "revision": revision_json(&revision), "layer": revision.layer, "errors": revision.errors.clone().unwrap_or_default(), "cursor": revision.id.to_string()}));
        }
        out
    };
    for frame in emit_revisions(&mut last) {
        send(&emit, frame).await?;
    }
    send(&emit, json!({"kind": "proposal", "proposal": pending_proposal(&server, &project_id)})).await?;
    let mut tick = tokio::time::interval(RESYNC);
    tick.tick().await;
    loop {
        tokio::select! {
            () = emit.closed() => return Ok(()),
            _ = tick.tick() => send(&emit, json!({"kind": "proposal", "proposal": pending_proposal(&server, &project_id)})).await?,
            change = watcher.recv() => match change {
                Ok(Change::Project { project_id: changed }) if changed == project_id => {
                    for frame in emit_revisions(&mut last) {
                        send(&emit, frame).await?;
                    }
                }
                Ok(Change::Proposal { project_id: changed }) if changed == project_id => {
                    for frame in emit_revisions(&mut last) {
                        send(&emit, frame).await?;
                    }
                    send(&emit, json!({"kind": "proposal", "proposal": pending_proposal(&server, &project_id)})).await?;
                }
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return Ok(()),
            }
        }
    }
}

pub async fn topic_resources(server: Arc<Server>, params: Value, emit: Emitter) -> TopicResult {
    let ids = strings(&params, "processIds");
    let interval = integer(&params, "intervalMs");
    let interval = Duration::from_millis(u64::try_from(if interval < 1000 { 2000 } else { interval }).unwrap_or(2000));
    let mut ticker = tokio::time::interval(interval);
    loop {
        tokio::select! {
            () = emit.closed() => return Ok(()),
            _ = ticker.tick() => {
                for id in &ids {
                    let Ok(mut sample) = usage_of(&server, id).await else { continue };
                    sample.insert("kind".into(), json!("sample"));
                    send(&emit, Value::Object(sample)).await?;
                }
            }
        }
    }
}

fn line_frame(kind: &str, id: &str, entry: &jk_logs::Entry, line: &str, instance: &str) -> Value {
    json!({
        "kind": kind, "processId": id, "stream": entry.stream.as_str(), "line": line,
        "id": entry.id, "timestamp": entry.timestamp.to_string(),
        "level": jk_logs::parse_level(line).map_or("", |l| l.as_str()), "instanceId": instance,
        "cursor": format!("{id}:{}", entry.id),
    })
}

async fn ids_for(server: &Server, workspace_id: &str) -> Vec<String> {
    if !workspace_id.is_empty() {
        return match server.engine.runtime_for(workspace_id).await {
            Ok((_, runtime)) => runtime.list().processes.into_iter().map(|p| p.process_id).collect(),
            Err(_) => Vec::new(),
        };
    }
    server
        .engine
        .loaded_workspaces()
        .iter()
        .filter_map(|w| w.loaded_runtime())
        .flat_map(|r| r.list().processes.into_iter().map(|p| p.process_id))
        .collect()
}

pub async fn topic_logs(server: Arc<Server>, params: Value, emit: Emitter) -> TopicResult {
    let workspace_id = text(&params, "workspaceId");
    let mut ids = strings(&params, "processIds");
    let backlog = usize::try_from(integer(&params, "backlog")).ok().filter(|b| *b > 0).unwrap_or(500);
    let contains = text(&params, "contains");
    let resume: HashMap<String, u64> = params
        .get("resume")
        .and_then(Value::as_object)
        .map(|map| map.iter().filter_map(|(k, v)| v.as_f64().map(|n| (k.clone(), n as u64))).collect())
        .unwrap_or_default();
    if ids.is_empty() {
        ids = ids_for(&server, &workspace_id).await;
    }
    let redactor = server.engine.redactor(&workspace_id);
    let (wake_tx, mut wake_rx) = mpsc::channel::<String>(SUB_QUEUE);
    let mut tasks = Vec::new();
    let mut last: HashMap<String, u64> = HashMap::new();
    let mut instances: HashMap<String, String> = HashMap::new();
    for id in &ids {
        let Ok((_, runtime)) = find_process(&server, id).await else { continue };
        let Some(process) = runtime.manager().get(id) else { continue };
        let mut changes = process.logs().subscribe();
        let tx = wake_tx.clone();
        let key = id.clone();
        tasks.push(tokio::spawn(async move {
            while changes.changed().await.is_ok() {
                let _ = tx.try_send(key.clone());
            }
        }));
        let instance = process.instance_id().unwrap_or_default();
        instances.insert(id.clone(), instance.clone());
        last.insert(id.clone(), process.logs().next_id());
        if let Some(cursor) = resume.get(id) {
            if let Some(oldest) = process.logs().oldest_id()
                && *cursor < oldest
                && oldest > 0
            {
                send(&emit, json!({"kind": "gap", "processId": id, "expected": cursor, "oldest": oldest})).await?;
            }
            last.insert(id.clone(), *cursor);
            continue;
        }
        let Ok(result) = runtime.logs(&GetLogsRequest { process_id: id.clone(), lines: backlog, ..GetLogsRequest::default() }) else {
            continue;
        };
        let mut lines = Vec::new();
        for entry in result.entries {
            if !contains.is_empty() && !entry.line.contains(&contains) {
                continue;
            }
            let line = redactor.redact(&entry.line);
            lines.push(json!({
                "processId": id, "stream": entry.stream, "line": line, "timestamp": entry.timestamp, "id": entry.id,
                "level": jk_logs::parse_level(&line).map_or("", |l| l.as_str()), "instanceId": instance, "cursor": format!("{id}:{}", entry.id),
            }));
            if let Some(slot) = last.get_mut(id) {
                *slot = (*slot).max(entry.id + 1);
            }
        }
        send(&emit, json!({"kind": "batch", "processId": id, "lines": lines})).await?;
    }
    let result = loop {
        tokio::select! {
            () = emit.closed() => break Ok(()),
            Some(id) = wake_rx.recv() => {
                let Ok((_, runtime)) = find_process(&server, &id).await else { continue };
                let Some(process) = runtime.manager().get(&id) else { continue };
                let current = process.instance_id().unwrap_or_default();
                if instances.get(&id) != Some(&current) {
                    instances.insert(id.clone(), current.clone());
                    if let Err(err) = send(&emit, json!({"kind": "instance", "processId": id, "instanceId": current})).await {
                        break Err(err);
                    }
                }
                let from = last.get(&id).copied().unwrap_or(0);
                let mut failed = None;
                for entry in process.logs().from(from) {
                    last.insert(id.clone(), entry.id + 1);
                    if !contains.is_empty() && !entry.line.contains(&contains) {
                        continue;
                    }
                    let line = redactor.redact(&entry.line);
                    if let Err(err) = send(&emit, line_frame("line", &id, &entry, &line, &current)).await {
                        failed = Some(err);
                        break;
                    }
                }
                if let Some(err) = failed {
                    break Err(err);
                }
            }
        }
    };
    for task in tasks {
        task.abort();
    }
    result
}

pub async fn topic_attach(server: Arc<Server>, params: Value, emit: Emitter) -> TopicResult {
    let id = text(&params, "processId");
    let backlog = usize::try_from(integer(&params, "backlog")).ok().filter(|b| *b > 0).unwrap_or(500);
    let (_, runtime) = find_process(&server, &id).await.map_err(|err| err.message)?;
    let process = runtime.manager().get(&id).ok_or_else(|| format!("unknown process {id:?}"))?;
    let mut changes = process.logs().subscribe();
    let mut last = process.logs().next_id();
    let result = runtime
        .logs(&GetLogsRequest { process_id: id.clone(), lines: backlog, ..GetLogsRequest::default() })
        .map_err(|err| err.to_string())?;
    let lines: Vec<Value> = result
        .entries
        .iter()
        .map(|entry| {
            last = last.max(entry.id + 1);
            json!({"data": entry.line, "stream": entry.stream, "id": entry.id, "timestamp": entry.timestamp, "cursor": entry.id.to_string()})
        })
        .collect();
    send(&emit, json!({"kind": "batch", "lines": lines})).await?;
    loop {
        tokio::select! {
            () = emit.closed() => return Ok(()),
            changed = changes.changed() => {
                if changed.is_err() {
                    return Ok(());
                }
                for entry in process.logs().from(last) {
                    last = entry.id + 1;
                    send(&emit, json!({"kind": "output", "data": entry.line, "stream": entry.stream.as_str(), "id": entry.id, "timestamp": entry.timestamp.to_string(), "cursor": format!("{id}:{}", entry.id)})).await?;
                }
            }
        }
    }
}

pub async fn run_topic(server: Arc<Server>, topic: &str, params: Value, emit: Emitter) -> TopicResult {
    match topic {
        "processes" => topic_processes(server, params, emit).await,
        "events" => topic_events(server, params, emit).await,
        "logs" => topic_logs(server, params, emit).await,
        "attach" => topic_attach(server, params, emit).await,
        "config" => topic_config(server, params, emit).await,
        "sessions" => topic_sessions(server, params, emit).await,
        "resources" => topic_resources(server, params, emit).await,
        "audit" => topic_audit(server, params, emit).await,
        other => Err(format!("unknown topic {other:?}")),
    }
}

pub fn spawn_stream(server: Arc<Server>, topic: &'static str, params: Value) -> http::Response<Body> {
    let (emit, _, response) = stream(true);
    tokio::spawn(async move {
        let _ = run_topic(server, topic, params, emit).await;
    });
    response
}

struct Connection {
    token: String,
    tx: mpsc::Sender<Value>,
    subs: Mutex<HashMap<String, JoinHandle<()>>>,
}

impl Connection {
    fn subs(&self) -> MutexGuard<'_, HashMap<String, JoinHandle<()>>> {
        self.subs.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[derive(Default)]
pub struct Hub {
    connections: Mutex<HashMap<String, Arc<Connection>>>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SubRequest {
    #[serde(rename = "streamId")]
    stream_id: String,
    sub: String,
    topic: String,
    params: serde_json::Map<String, Value>,
    cursor: serde_json::Map<String, Value>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ConnectRequest {
    subscriptions: Vec<SubRequest>,
}

fn stream_id() -> String {
    let mut bytes = [0u8; 16];
    let _ = getrandom::fill(&mut bytes);
    hex::encode(bytes)
}

fn start_sub(server: &Arc<Server>, connection: &Arc<Connection>, request: SubRequest) {
    let mut params = request.params;
    params.extend(request.cursor);
    let emit = Emitter::lossy(connection.tx.clone(), &request.sub);
    let server = Arc::clone(server);
    let topic = request.topic.clone();
    let task = tokio::spawn(async move {
        if let Err(err) = run_topic(server, &topic, Value::Object(params), emit.clone()).await
            && !emit.is_closed()
        {
            let _ = emit.emit(json!({"kind": "error", "error": err})).await;
        }
    });
    if let Some(old) = connection.subs().insert(request.sub, task) {
        old.abort();
    }
}

impl Hub {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Arc<Connection>>> {
        self.connections.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn connection(&self, id: &str, token: &str) -> ApiResult<Arc<Connection>> {
        let connection = self.lock().get(id).cloned().ok_or_else(|| ApiError::new(format!("not_found: unknown streamId {id:?}")))?;
        if connection.token != token {
            return Err(ApiError::new("permission_denied: stream belongs to another token"));
        }
        Ok(connection)
    }
}

pub async fn connect(server: Arc<Server>, ctx: &Ctx, body: Value) -> http::Response<Body> {
    let request: ConnectRequest = decode(&body).unwrap_or_default();
    let (emit, tx, response) = stream(true);
    let id = stream_id();
    let connection = Arc::new(Connection { token: ctx.bearer.clone(), tx: tx.clone(), subs: Mutex::new(HashMap::new()) });
    server.hub.lock().insert(id.clone(), Arc::clone(&connection));
    server.streams.fetch_add(1, Ordering::Relaxed);
    let _ = emit.emit(json!({"kind": "hello", "streamId": id, "heartbeatMs": crate::http::HEARTBEAT.as_millis() as u64})).await;
    for sub in request.subscriptions {
        if !sub.sub.is_empty() && !sub.topic.is_empty() {
            start_sub(&server, &connection, sub);
        }
    }
    let watcher = Arc::clone(&server);
    tokio::spawn(async move {
        tx.closed().await;
        watcher.streams.fetch_sub(1, Ordering::Relaxed);
        let removed = watcher.hub.lock().remove(&id);
        if let Some(connection) = removed {
            for (_, task) in connection.subs().drain() {
                task.abort();
            }
        }
    });
    response
}

pub async fn subscribe(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let request: SubRequest = decode(&body)?;
    let connection = server.hub.connection(&request.stream_id, &ctx.bearer)?;
    let sub = request.sub.clone();
    start_sub(server, &connection, request);
    Ok(json!({"sub": sub}))
}

pub async fn unsubscribe(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let request: SubRequest = decode(&body)?;
    let connection = server.hub.connection(&request.stream_id, &ctx.bearer)?;
    let task = connection.subs().remove(&request.sub);
    let existed = task.is_some();
    if let Some(task) = task {
        task.abort();
    }
    Ok(json!({"sub": request.sub, "unsubscribed": existed}))
}
