use std::path::Path;
use std::sync::Arc;

use jk_engine::{SessionKind, WorkspaceRuntime};
use jk_proto::api::{GetEventsRequest, SubscribeEventsRequest};
use jk_store::{EventQuery, NewWorkspace, Workspace};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::http::{ApiError, ApiResult, Body, Ctx, decode, stream};
use crate::process::find_process;
use crate::realtime::{audit_json, event_json, session_json, spawn_stream};
use crate::server::Server;

pub fn workspace_json(workspace: &Workspace) -> Value {
    json!({
        "id": workspace.id, "projectId": workspace.project_id, "path": workspace.path,
        "confirmed": workspace.confirmed, "lastSeenAt": workspace.last_seen_at.unwrap_or(0),
        "gitCommonDir": workspace.git_common_dir.clone().unwrap_or_default(),
    })
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct ProjectBody {
    path: String,
    project_id: String,
    name: String,
    include_workspaces: bool,
    child_project_id: String,
    parent_project_id: String,
    dry_run: bool,
}

pub async fn resolve(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: ProjectBody = decode(&body)?;
    if request.path.is_empty() {
        return Err("path required".into());
    }
    let resolution = server.engine.resolve_workspace(Path::new(&request.path))?;
    let name = server.engine.store().project(&resolution.project_id).ok().flatten().map(|p| p.name).unwrap_or_default();
    let path = server.engine.store().workspace(&resolution.workspace_id).ok().flatten().map(|w| w.path).unwrap_or_default();
    Ok(json!({
        "projectId": resolution.project_id, "workspaceId": resolution.workspace_id, "projectName": name, "workspacePath": path,
        "newlyCreated": resolution.newly_created, "attachedSubpath": resolution.attached_subpath.clone().unwrap_or_default(),
    }))
}

pub async fn list(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: ProjectBody = decode(&body)?;
    let store = server.engine.store();
    let projects: Vec<Value> = store
        .projects()?
        .into_iter()
        .map(|project| {
            let workspaces = store.workspaces(&project.id).unwrap_or_default();
            let mut item = json!({"id": project.id, "name": project.name, "configMode": project.config_mode, "lastUsedAt": project.last_used_at.unwrap_or(0), "workspaceCount": workspaces.len()});
            if request.include_workspaces {
                item["workspaces"] = json!(workspaces.iter().map(workspace_json).collect::<Vec<_>>());
            }
            item
        })
        .collect();
    Ok(json!({"projects": projects}))
}

pub async fn get(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: ProjectBody = decode(&body)?;
    let store = server.engine.store();
    let project =
        store.project(&request.project_id)?.ok_or_else(|| ApiError::new(format!("project not found: {:?}", request.project_id)))?;
    let workspaces: Vec<Value> = store.workspaces(&project.id).unwrap_or_default().iter().map(workspace_json).collect();
    Ok(
        json!({"project": {"id": project.id, "name": project.name, "configMode": project.config_mode, "lastUsedAt": project.last_used_at.unwrap_or(0), "workspaces": workspaces}}),
    )
}

pub async fn update(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let request: ProjectBody = decode(&body)?;
    let store = server.engine.store();
    let project =
        store.project(&request.project_id)?.ok_or_else(|| ApiError::new(format!("project not found: {:?}", request.project_id)))?;
    ctx.note_scope("", &request.project_id);
    ctx.note_args(json!({"projectId": request.project_id, "name": request.name}));
    let name = if request.name.is_empty() { project.name } else { request.name };
    store.rename_project(&project.id, &name)?;
    Ok(json!({"project": {"id": project.id, "name": name}}))
}

pub async fn workspaces(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: ProjectBody = decode(&body)?;
    let list: Vec<Value> = server.engine.store().workspaces(&request.project_id)?.iter().map(workspace_json).collect();
    Ok(json!({"workspaces": list}))
}

pub async fn link(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let request: ProjectBody = decode(&body)?;
    if request.project_id.is_empty() || request.path.is_empty() {
        return Err("projectId and path required".into());
    }
    ctx.note_scope("", &request.project_id);
    ctx.note_args(json!({"projectId": request.project_id, "path": request.path}));
    let path = std::path::absolute(&request.path).map_err(|err| ApiError::new(err.to_string()))?;
    let text = path.display().to_string();
    let store = server.engine.store();
    if let Some(existing) = store.workspace_at_path(&text)? {
        if existing.project_id != request.project_id {
            return Err(ApiError::invalid(format!("{text} already belongs to another project")));
        }
        return Ok(json!({"workspace": workspace_json(&existing)}));
    }
    let (dev, ino) = jk_project::dev_ino(&path).unwrap_or((0, 0));
    let workspace = store.create_workspace(&NewWorkspace {
        project_id: &request.project_id,
        path: &text,
        dev,
        ino,
        git_common_dir: None,
        git_worktree: false,
        branch_hint: None,
    })?;
    Ok(json!({"workspace": workspace_json(&workspace)}))
}

pub async fn forget(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let request: ProjectBody = decode(&body)?;
    ctx.note_scope("", &request.project_id);
    ctx.note_args(json!({"projectId": request.project_id}));
    server.engine.store().forget_project(&request.project_id)?;
    Ok(json!({"forgotten": request.project_id}))
}

pub async fn gc(server: &Arc<Server>, _ctx: &Ctx, _body: Value) -> ApiResult {
    let store = server.engine.store();
    let mut missing = Vec::new();
    for project in store.projects().unwrap_or_default() {
        for workspace in store.workspaces(&project.id).unwrap_or_default() {
            if !Path::new(&workspace.path).exists() {
                let _ = store.mark_workspace_missing(&workspace.id);
                missing.push(workspace.id);
            }
        }
    }
    Ok(json!({"removedWorkspaces": missing}))
}

pub async fn nested(server: &Arc<Server>, _ctx: &Ctx, _body: Value) -> ApiResult {
    Ok(json!({"nested": server.engine.nested_projects()?}))
}

pub async fn merge_nested(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let request: ProjectBody = decode(&body)?;
    ctx.note_scope("", &request.parent_project_id);
    ctx.note_args(
        json!({"childProjectId": request.child_project_id, "parentProjectId": request.parent_project_id, "dryRun": request.dry_run}),
    );
    let report = if request.dry_run {
        server.engine.preview_nested_merge(&request.child_project_id, &request.parent_project_id)?
    } else {
        let session = Some(ctx.session.as_str()).filter(|s| !s.is_empty());
        server.engine.merge_nested_project(&request.child_project_id, &request.parent_project_id, session).await?
    };
    Ok(serde_json::to_value(report).unwrap_or_default())
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct EventBody {
    workspace_id: String,
    process_id: String,
    process_ids: Vec<String>,
    since: Value,
    before: String,
    limit: usize,
    types: Vec<String>,
    order: String,
    tail: usize,
    session_id: String,
    subscription_id: String,
}

fn number(value: &Value) -> i64 {
    match value {
        Value::Number(n) => n.as_i64().unwrap_or(0),
        Value::String(s) => s.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

pub async fn list_events(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: EventBody = decode(&body)?;
    let limit = match request.limit {
        0 => 200,
        n => n.min(1000),
    };
    let store = server.engine.store();
    let mut rows = store.query_events(&EventQuery {
        workspace_id: Some(request.workspace_id.clone()).filter(|w| !w.is_empty()),
        process_id: Some(request.process_id.clone()).filter(|p| !p.is_empty()),
        since: number(&request.since),
        before: Some(request.before.trim().parse::<i64>().unwrap_or(0)).filter(|b| *b > 0),
        kinds: request.types.clone(),
        limit: limit + 1,
        descending: request.order == "desc",
    })?;
    let has_more = rows.len() > limit;
    rows.truncate(limit);
    let next_before = rows.last().map(|r| r.id.to_string()).unwrap_or_default();
    let events: Vec<Value> = rows.iter().map(event_json).collect();
    Ok(json!({"events": events, "nextBefore": next_before, "latestId": store.latest_event_id().unwrap_or(0), "hasMore": has_more}))
}

pub fn watch_events(server: Arc<Server>, body: &Value) -> http::Response<Body> {
    let request: EventBody = decode(body).unwrap_or_default();
    let params = json!({"workspaceId": request.workspace_id, "processIds": request.process_ids, "types": request.types, "since": number(&request.since), "tail": request.tail});
    spawn_stream(server, "events", params)
}

async fn event_workspace(server: &Server, request: &EventBody) -> Option<String> {
    if !request.workspace_id.is_empty() {
        return Some(request.workspace_id.clone());
    }
    if let Some(session) = server.engine.sessions().get(&request.session_id).filter(|s| !s.workspace_id.is_empty()) {
        return Some(session.workspace_id);
    }
    if request.process_id.is_empty() {
        return None;
    }
    find_process(server, &request.process_id).await.ok().map(|(w, _)| w.workspace_id().to_owned())
}

pub async fn subscribe_events(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let mut request: EventBody = decode(&body)?;
    if request.session_id.is_empty() {
        request.session_id.clone_from(&ctx.session);
    }
    let workspace = event_workspace(server, &request).await.ok_or_else(|| ApiError::invalid("workspaceId required"))?;
    let client = if request.session_id.is_empty() { "anonymous".to_owned() } else { request.session_id.clone() };
    let (_, runtime) = server.engine.runtime_for(&workspace).await?;
    let since = match &request.since {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    };
    let result = runtime.subscribe_events(
        &client,
        &SubscribeEventsRequest { process_id: request.process_id.clone(), types: request.types.clone(), since },
    )?;
    server.engine.bind_subscription(&result.subscription_id, &workspace, &client);
    Ok(json!({"subscription_id": result.subscription_id, "subscriptionId": result.subscription_id}))
}

pub async fn drain_events(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: EventBody = decode(&body)?;
    let binding = server
        .engine
        .subscription(&request.subscription_id)
        .ok_or_else(|| ApiError::new(format!("not_found: unknown subscription {:?}", request.subscription_id)))?;
    let (_, runtime) = server.engine.runtime_for(&binding.workspace_id).await?;
    match runtime.get_events(&request.subscription_id, request.limit) {
        Ok(result) => Ok(serde_json::to_value(result).unwrap_or_default()),
        Err(err) => {
            server.engine.forget_subscription(&request.subscription_id);
            let _ = GetEventsRequest::default();
            Err(err.into())
        }
    }
}

pub async fn unsubscribe_events(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: EventBody = decode(&body)?;
    let binding = server.engine.subscription(&request.subscription_id);
    if let Some(binding) = &binding {
        if let Ok((_, runtime)) = server.engine.runtime_for(&binding.workspace_id).await {
            let _ = runtime.unsubscribe_events(&binding.client, &request.subscription_id);
        }
        server.engine.forget_subscription(&request.subscription_id);
    }
    Ok(json!({"subscription_id": request.subscription_id, "subscriptionId": request.subscription_id, "unsubscribed": binding.is_some()}))
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct SessionBody {
    session_id: String,
    kind: String,
    harness: String,
    harness_version: String,
    client_name: String,
    client_pid: u32,
    pid: u32,
    workspace_id: String,
    limit: usize,
    window_ms: i64,
    buckets: usize,
}

pub async fn register(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: SessionBody = decode(&body)?;
    let kind = SessionKind::parse(&request.kind).unwrap_or(SessionKind::Mcp);
    let pid = if request.client_pid == 0 { request.pid } else { request.client_pid };
    let sessions = server.engine.sessions();
    let session = sessions.register(kind, &request.harness, Some(pid).filter(|p| *p > 0), &request.workspace_id);
    let _ = sessions.update(&session.id, |s| {
        s.harness_version.clone_from(&request.harness_version);
        s.client_name.clone_from(&request.client_name);
    });
    let store = server.engine.store();
    let some = |text: &str| Some(text.to_owned()).filter(|t| !t.is_empty());
    let (workspace, harness_version) = (some(&session.workspace_id), some(&request.harness_version));
    let _ = store.create_session(&session.id, kind.as_str(), Some(&session.harness), Some(i64::from(pid)), workspace.as_deref());
    let _ = store.update_session(&session.id, Some(&session.harness), harness_version.as_deref(), workspace.as_deref());
    Ok(json!({"sessionId": session.id}))
}

pub async fn update_session(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: SessionBody = decode(&body)?;
    if request.session_id.is_empty() {
        return Err(ApiError::invalid("sessionId required"));
    }
    let sessions = server.engine.sessions();
    sessions
        .update(&request.session_id, |s| {
            if !request.harness.is_empty() {
                s.harness.clone_from(&request.harness);
            }
            if !request.harness_version.is_empty() {
                s.harness_version.clone_from(&request.harness_version);
            }
            if !request.client_name.is_empty() {
                s.client_name.clone_from(&request.client_name);
            }
        })
        .map_err(ApiError::new)?;
    if !request.workspace_id.is_empty() {
        sessions.set_workspace(&request.session_id, &request.workspace_id).map_err(ApiError::new)?;
    }
    let session = sessions.get(&request.session_id).ok_or_else(|| ApiError::new(format!("not_found: session {:?}", request.session_id)))?;
    let some = |text: &str| Some(text.to_owned()).filter(|t| !t.is_empty());
    let (version, workspace) = (some(&session.harness_version), some(&session.workspace_id));
    let _ = server.engine.store().update_session(&session.id, Some(&session.harness), version.as_deref(), workspace.as_deref());
    Ok(json!({"session": session_json(&session)}))
}

fn touch(server: &Server, id: &str) {
    let _ = server.engine.sessions().heartbeat(id);
    let _ = server.engine.store().heartbeat_session(id);
}

pub async fn ping(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: SessionBody = decode(&body)?;
    server.engine.sessions().heartbeat(&request.session_id).map_err(ApiError::new)?;
    let _ = server.engine.store().heartbeat_session(&request.session_id);
    Ok(json!({"ok": true}))
}

pub fn close_session(server: &Server, id: &str) -> ApiResult<()> {
    server.engine.sessions().close(id).map_err(ApiError::new)?;
    let _ = server.engine.store().close_session(id);
    server.engine.session_closed(id);
    Ok(())
}

pub fn heartbeat(server: Arc<Server>, body: &Value) -> http::Response<Body> {
    let request: SessionBody = decode(body).unwrap_or_default();
    let (emit, _, response) = stream(true);
    tokio::spawn(async move {
        touch(&server, &request.session_id);
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(30));
        ticker.tick().await;
        loop {
            tokio::select! {
                () = emit.closed() => break,
                _ = ticker.tick() => {
                    touch(&server, &request.session_id);
                    if emit.emit(json!({"ok": true})).await.is_err() {
                        break;
                    }
                }
            }
        }
        let _ = close_session(&server, &request.session_id);
    });
    response
}

pub async fn list_sessions(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: SessionBody = decode(&body)?;
    let sessions: Vec<Value> = server
        .engine
        .sessions()
        .list()
        .iter()
        .filter(|s| request.workspace_id.is_empty() || s.workspace_id == request.workspace_id)
        .map(session_json)
        .collect();
    Ok(json!({"sessions": sessions}))
}

pub async fn get_session(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: SessionBody = decode(&body)?;
    let session = server
        .engine
        .sessions()
        .get(&request.session_id)
        .ok_or_else(|| ApiError::new(format!("session not found: {:?}", request.session_id)))?;
    Ok(json!({"session": session_json(&session)}))
}

pub async fn close(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: SessionBody = decode(&body)?;
    close_session(server, &request.session_id)?;
    Ok(json!({"closed": true}))
}

pub async fn list_audit(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: SessionBody = decode(&body)?;
    let limit = if request.limit == 0 || request.limit > 500 { 100 } else { request.limit };
    let rows = server.engine.store().audit(Some(request.workspace_id.as_str()).filter(|w| !w.is_empty()), limit)?;
    Ok(json!({"entries": rows.iter().map(audit_json).collect::<Vec<_>>()}))
}

pub async fn error_rate(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: SessionBody = decode(&body)?;
    let window_ms = match request.window_ms {
        n if n <= 0 => 3_600_000,
        n => n.min(7 * 24 * 3_600_000),
    };
    let buckets = if request.buckets == 0 || request.buckets > 240 { 60 } else { request.buckets };
    let now = jiff::Timestamp::now();
    let window = std::time::Duration::from_millis(u64::try_from(window_ms).unwrap_or(0));
    let from = now.checked_sub(jiff::SignedDuration::try_from(window).unwrap_or_default()).unwrap_or(now);
    let width = window / u32::try_from(buckets).unwrap_or(60);
    let mut series = Vec::new();
    let workspaces: Vec<Arc<WorkspaceRuntime>> = server.engine.loaded_workspaces();
    for workspace in workspaces.iter().filter(|w| request.workspace_id.is_empty() || w.workspace_id() == request.workspace_id) {
        let Some(runtime) = workspace.loaded_runtime() else { continue };
        for process in runtime.list().processes {
            let Ok((counts, total)) = runtime.error_buckets(&process.process_id, from, width, buckets) else { continue };
            let mut entry = json!({"processId": process.process_id, "command": process.command, "status": process.status, "workspaceId": workspace.workspace_id(), "counts": counts, "total": total});
            if !process.app.is_empty() {
                entry["app"] = json!(process.app);
            }
            series.push(entry);
        }
    }
    Ok(json!({"from": from.as_millisecond(), "to": now.as_millisecond(), "bucketMs": width.as_millis() as u64, "series": series}))
}
