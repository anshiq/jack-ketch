use std::collections::BTreeMap;
use std::sync::Arc;

use jk_engine::{ApplyConfig, LAYER_PROJECT, LAYER_WORKSPACE, WorkspaceRuntime, hash_app};
use jk_store::Store;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::http::{ApiError, ApiResult, Body, Ctx, decode};
use crate::realtime::{pending_proposal, revision_json, spawn_stream};
use crate::server::Server;

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct ConfigBody {
    workspace_id: String,
    project_id: String,
    layer: String,
    #[serde(alias = "toml")]
    yaml: String,
    base_revision: i64,
    message: String,
    restart_affected: bool,
    session_id: String,
    revision: i64,
    limit: usize,
    proposal_id: String,
    action: String,
    since: i64,
}

fn errors_json(errors: &[jk_config::ValidationError]) -> Vec<Value> {
    errors.iter().map(|e| json!({"line": e.line, "column": e.column, "path": e.path, "message": e.message})).collect()
}

fn stored(store: &Store, project: &str, layer: &str, workspace: &str) -> String {
    store.config(project, layer, workspace).ok().flatten().map(|c| c.content).unwrap_or_default()
}

async fn scope(server: &Server, workspace_id: &str, project_id: &str) -> ApiResult<(Arc<WorkspaceRuntime>, String)> {
    if !workspace_id.is_empty() {
        return Ok((server.engine.workspace(workspace_id)?, workspace_id.to_owned()));
    }
    if project_id.is_empty() {
        return Err("workspaceId or projectId required".into());
    }
    let first = server
        .engine
        .store()
        .workspaces(project_id)
        .unwrap_or_default()
        .into_iter()
        .next()
        .ok_or_else(|| ApiError::new(format!("project has no workspaces: {project_id:?}")))?;
    Ok((server.engine.workspace(&first.id)?, first.id))
}

fn latest_revision(store: &Store, project: &str, layer: &str) -> i64 {
    store.revisions(project, Some(layer), 1).ok().and_then(|r| r.first().map(|r| r.id)).unwrap_or(0)
}

pub async fn get(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: ConfigBody = decode(&body)?;
    let (workspace, workspace_id) = scope(server, &request.workspace_id, &request.project_id).await?;
    let (workspace, runtime) = server.engine.runtime_for(&workspace_id).await.map(|(w, r)| (w, Some(r))).unwrap_or((workspace, None));
    let project = workspace.project_id().to_owned();
    let store = server.engine.store();
    let resolved = workspace.resolved();
    let auto: BTreeMap<String, String> =
        store.config_sync(&project).ok().and_then(|s| serde_json::from_str(&s.auto_apps_json).ok()).unwrap_or_default();
    let (apps, provenance, auto_apps, warnings) = match &resolved {
        Some(resolved) => (
            serde_json::to_value(&resolved.apps).unwrap_or_default(),
            serde_json::to_value(&resolved.provenance).unwrap_or_default(),
            resolved
                .apps
                .iter()
                .filter(|(name, app)| auto.get(*name).is_some_and(|h| *h == hash_app(app)))
                .map(|(name, _)| name.clone())
                .collect::<Vec<_>>(),
            resolved.warnings.clone(),
        ),
        None => (json!({}), json!({}), Vec::new(), Vec::new()),
    };
    let app_infos: Vec<Value> = match &runtime {
        Some(runtime) => runtime
            .apps()
            .apps
            .into_iter()
            .map(|mut info| {
                info.auto = auto_apps.contains(&info.name);
                serde_json::to_value(info).unwrap_or_default()
            })
            .collect(),
        None => Vec::new(),
    };
    let project_text = stored(store, &project, LAYER_PROJECT, "");
    let workspace_text = stored(store, &project, LAYER_WORKSPACE, &workspace_id);
    let mut raw = serde_json::Map::new();
    let mut layer_errors = serde_json::Map::new();
    for (name, text) in [("project", &project_text), ("workspace", &workspace_text)] {
        if !text.is_empty() {
            raw.insert(name.into(), json!(text));
            layer_errors.insert(name.into(), json!(errors_json(&jk_config::validate(text))));
        }
    }
    let active = store.config(&project, LAYER_PROJECT, "").ok().flatten().and_then(|c| c.active_rev).unwrap_or(0);
    let revision = if active != 0 { active } else { latest_revision(store, &project, LAYER_PROJECT) };
    Ok(json!({
        "projectId": project, "workspaceId": workspace_id,
        "apps": apps, "appInfos": app_infos, "provenance": provenance, "autoApps": auto_apps, "raw": raw,
        "configSource": "db", "configFormat": "toml", "configRevision": revision, "revision": revision,
        "layers": [
            {"name": "project", "path": "", "exists": !project_text.is_empty(), "writable": true},
            {"name": "workspace", "path": "", "exists": !workspace_text.is_empty(), "writable": true},
        ],
        "pendingProposal": pending_proposal(server, &project), "layerErrors": layer_errors, "warnings": warnings,
    }))
}

pub async fn schema(_server: &Arc<Server>, _ctx: &Ctx, _body: Value) -> ApiResult {
    let schema: Value =
        serde_json::from_str(jk_config::JSON_SCHEMA).map_err(|err| ApiError::new(format!("embedded schema is invalid JSON: {err}")))?;
    Ok(json!({"schema": schema}))
}

pub async fn validate(_server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: ConfigBody = decode(&body)?;
    let errors = jk_config::validate(&request.yaml);
    let warnings = jk_config::parse(&request.yaml).map(|c| jk_config::deprecation_warnings(&c)).unwrap_or_default();
    Ok(json!({"valid": errors.is_empty(), "errors": errors_json(&errors), "warnings": warnings}))
}

fn unified_diff(old: &str, new: &str) -> String {
    let lines = |text: &str| {
        if text.is_empty() { Vec::new() } else { text.trim_end_matches('\n').split('\n').map(str::to_owned).collect::<Vec<_>>() }
    };
    let (old, new) = (lines(old), lines(new));
    let mut out = String::new();
    for index in 0..old.len().max(new.len()) {
        let (a, b) = (old.get(index).map_or("", String::as_str), new.get(index).map_or("", String::as_str));
        if a != b {
            if !a.is_empty() {
                out.push_str(&format!("- {a}\n"));
            }
            if !b.is_empty() {
                out.push_str(&format!("+ {b}\n"));
            }
        }
    }
    out
}

pub async fn plan(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: ConfigBody = decode(&body)?;
    let (_, workspace_id) = scope(server, &request.workspace_id, "").await?;
    let (workspace, _) = server.engine.runtime_for(&workspace_id).await?;
    let old = workspace.resolved().map(|r| r.apps).unwrap_or_default();
    let new = match jk_config::parse(&request.yaml) {
        Ok(config) => config,
        Err(errors) => return Ok(json!({"errors": errors_json(&errors)})),
    };
    let mut running: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for row in server.engine.store().processes(&workspace_id).unwrap_or_default() {
        if let Some(app) = row.app.filter(|a| !a.is_empty()) {
            running.entry(app).or_default().push(row.id);
        }
    }
    let store = server.engine.store();
    let latest = latest_revision(store, workspace.project_id(), LAYER_PROJECT);
    let stale = request.base_revision != 0 && latest != 0 && request.base_revision != latest;
    let current = stored(store, workspace.project_id(), LAYER_PROJECT, "");
    Ok(
        json!({"changes": jk_config::plan(&old, &new.apps, &running), "latestRevision": latest, "stale": stale, "diff": unified_diff(&current, &request.yaml)}),
    )
}

pub async fn apply(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let mut request: ConfigBody = decode(&body)?;
    if !request.workspace_id.is_empty() && request.project_id.is_empty() {
        request.project_id = server.engine.workspace(&request.workspace_id).map(|w| w.project_id().to_owned()).unwrap_or_default();
    }
    if request.project_id.is_empty() || request.yaml.is_empty() {
        return Err("projectId and yaml required".into());
    }
    ctx.note_scope(&request.workspace_id, &request.project_id);
    ctx.note_args(json!({"layer": request.layer, "baseRevision": request.base_revision, "message": request.message}));
    let errors = jk_config::validate(&request.yaml);
    if !errors.is_empty() {
        return Ok(json!({"applied": false, "errors": errors_json(&errors)}));
    }
    let layer = if request.layer.is_empty() { LAYER_PROJECT } else { request.layer.as_str() };
    if layer != LAYER_PROJECT && layer != LAYER_WORKSPACE {
        return Err(format!("unknown layer {:?} (want project|workspace)", request.layer).into());
    }
    if layer == LAYER_WORKSPACE && request.workspace_id.is_empty() {
        return Err("workspaceId required for layer=workspace".into());
    }
    let latest = latest_revision(server.engine.store(), &request.project_id, layer);
    if latest != 0 && request.base_revision != 0 && latest != request.base_revision {
        return Err(format!("stale_revision: base {}, latest {latest}", request.base_revision).into());
    }
    let session = if request.session_id.is_empty() { ctx.session.clone() } else { request.session_id.clone() };
    let (revision, restarted) = server
        .engine
        .apply_config(&ApplyConfig {
            project_id: &request.project_id,
            layer,
            workspace_id: &request.workspace_id,
            text: &request.yaml,
            source: "api",
            session_id: Some(session.as_str()).filter(|s| !s.is_empty()),
            message: &request.message,
            restart_affected: request.restart_affected,
        })
        .await?;
    Ok(json!({"applied": true, "revision": revision, "restarted": restarted}))
}

pub async fn revisions(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: ConfigBody = decode(&body)?;
    let layer = Some(request.layer.as_str()).filter(|l| !l.is_empty());
    let limit = if request.limit == 0 { 50 } else { request.limit };
    let list = server.engine.store().revisions(&request.project_id, layer, limit)?;
    Ok(json!({"revisions": list.iter().map(revision_json).collect::<Vec<_>>()}))
}

pub async fn revision(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: ConfigBody = decode(&body)?;
    let store = server.engine.store();
    let revision = store.revision(request.revision)?.ok_or_else(|| ApiError::new(format!("revision not found: {}", request.revision)))?;
    let previous = if revision.id > 1 {
        store
            .revision(revision.id - 1)
            .ok()
            .flatten()
            .filter(|p| p.project_id == revision.project_id)
            .map(|p| p.content)
            .unwrap_or_default()
    } else {
        String::new()
    };
    Ok(json!({"revision": revision_json(&revision), "content": revision.content, "previousContent": previous}))
}

pub async fn rollback(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let request: ConfigBody = decode(&body)?;
    let store = server.engine.store();
    let revision = store.revision(request.revision)?.ok_or_else(|| ApiError::new(format!("revision not found: {}", request.revision)))?;
    if revision.project_id != request.project_id {
        return Err(format!("revision {} belongs to another project", request.revision).into());
    }
    ctx.note_scope(&request.workspace_id, &request.project_id);
    ctx.note_args(json!({"revision": request.revision, "baseRevision": request.base_revision, "message": request.message}));
    let layer = if revision.layer.is_empty() { LAYER_PROJECT.to_owned() } else { revision.layer.clone() };
    let mut workspace_id = request.workspace_id.clone();
    if layer == LAYER_WORKSPACE && workspace_id.is_empty() {
        workspace_id = store
            .workspaces(&request.project_id)
            .unwrap_or_default()
            .into_iter()
            .next()
            .map(|w| w.id)
            .ok_or("workspaceId required for layer=workspace")?;
    }
    let latest = latest_revision(store, &request.project_id, &layer);
    if latest != 0 && request.base_revision != 0 && latest != request.base_revision {
        return Err(format!("stale_revision: base {}, latest {latest}", request.base_revision).into());
    }
    let (new_revision, _) = server
        .engine
        .apply_config(&ApplyConfig {
            project_id: &request.project_id,
            layer: &layer,
            workspace_id: &workspace_id,
            text: &revision.content,
            source: "rollback",
            session_id: Some(ctx.session.as_str()).filter(|s| !s.is_empty()),
            message: &request.message,
            restart_affected: false,
        })
        .await?;
    Ok(json!({"applied": true, "revision": new_revision}))
}

pub async fn resolve_proposal(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let request: ConfigBody = decode(&body)?;
    if request.project_id.is_empty() || request.action.is_empty() {
        return Err("projectId and action required".into());
    }
    if request.action != "approve" && request.action != "dismiss" {
        return Err(format!("unknown action {:?} (want approve|dismiss)", request.action).into());
    }
    ctx.note_scope("", &request.project_id);
    ctx.note_args(json!({"proposalId": request.proposal_id, "action": request.action, "message": request.message}));
    let store = server.engine.store();
    let sync = store.config_sync(&request.project_id)?;
    let json = sync
        .proposal_json
        .clone()
        .filter(|j| !j.is_empty())
        .ok_or_else(|| ApiError::new(format!("no pending proposal for project {:?}", request.project_id)))?;
    let proposal: jk_proto::engine::ConfigProposal = serde_json::from_str(&json).map_err(|err| ApiError::new(err.to_string()))?;
    if !request.proposal_id.is_empty() && proposal.id != request.proposal_id {
        return Err(format!("proposal {:?} no longer current", request.proposal_id).into());
    }
    if request.action == "dismiss" {
        store.clear_proposal(&request.project_id)?;
        let signature = store
            .workspaces(&request.project_id)
            .unwrap_or_default()
            .first()
            .map(|w| jk_config::signature(std::path::Path::new(&w.path)))
            .unwrap_or_default();
        let _ = store.put_config_sync(&request.project_id, &signature, &sync.auto_apps_json);
        return Ok(json!({"dismissed": true, "proposalId": proposal.id}));
    }
    let (revision, restarted) = server
        .engine
        .apply_config(&ApplyConfig {
            project_id: &request.project_id,
            layer: LAYER_PROJECT,
            workspace_id: "",
            text: &proposal.toml,
            source: "proposal",
            session_id: Some(ctx.session.as_str()).filter(|s| !s.is_empty()),
            message: &request.message,
            restart_affected: false,
        })
        .await?;
    store.clear_proposal(&request.project_id)?;
    Ok(json!({"applied": true, "revision": revision, "restarted": restarted, "proposalId": proposal.id}))
}

pub fn watch(server: Arc<Server>, body: &Value) -> http::Response<Body> {
    let request: ConfigBody = decode(body).unwrap_or_default();
    spawn_stream(server, "config", json!({"projectId": request.project_id, "since": request.since}))
}
