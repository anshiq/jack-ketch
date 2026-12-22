use std::sync::Arc;

use jk_proto::api::{GetErrorsRequest, ProbeRequest, RunChecksRequest, SaveRunRequest};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::http::{ApiError, ApiResult, Ctx, decode, to_map};
use crate::logs::redact_diagnosis;
use crate::process::find_process;
use crate::server::Server;

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct AssistBody {
    process_id: String,
    workspace_id: String,
    entries: Vec<String>,
    action: String,
}

pub async fn diagnose(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: AssistBody = decode(&body)?;
    let (workspace, runtime) = find_process(server, &request.process_id).await?;
    let mut diagnosis = runtime.diagnose(&request.process_id)?;
    redact_diagnosis(&mut diagnosis, &server.engine.redactor(workspace.workspace_id()));
    Ok(serde_json::to_value(diagnosis).unwrap_or_default())
}

pub async fn errors(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: GetErrorsRequest = decode(&body)?;
    if request.process_id.is_empty() {
        return Err(ApiError::invalid("process_id required"));
    }
    let (workspace, runtime) = find_process(server, &request.process_id).await?;
    let mut result = runtime.errors(&request)?;
    let redactor = server.engine.redactor(workspace.workspace_id());
    if !redactor.is_empty() {
        for group in &mut result.groups {
            group.message = redactor.redact(&group.message);
            for line in &mut group.sample {
                *line = redactor.redact(line);
            }
        }
    }
    Ok(serde_json::to_value(result).unwrap_or_default())
}

pub async fn outcome(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: AssistBody = decode(&body)?;
    let (_, runtime) = find_process(server, &request.process_id).await?;
    Ok(serde_json::to_value(runtime.outcome(&request.process_id)?).unwrap_or_default())
}

pub async fn probe(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let request: ProbeRequest = decode(&body)?;
    let (workspace, runtime) = find_process(server, &request.process_id).await?;
    ctx.note_scope(workspace.workspace_id(), workspace.project_id());
    ctx.note_args(json!({"processId": request.process_id, "method": request.method, "url": request.url, "tcp": request.tcp, "confirmed": request.confirmed, "credential": request.credential}));
    match runtime.probe(&request).await {
        Ok(result) => Ok(serde_json::to_value(result).unwrap_or_default()),
        Err(jk_runtime::Error::Confirm(reason)) => {
            let error = jk_runtime::Error::Confirm(reason.clone()).to_string();
            Ok(json!({"needsConfirmation": true, "reason": reason, "error": error}))
        }
        Err(err) => Err(err.into()),
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ChecksBody {
    #[serde(flatten)]
    checks: RunChecksRequest,
    #[serde(rename = "workspaceId")]
    workspace_id: String,
}

pub async fn run_checks(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let request: ChecksBody = decode(&body)?;
    let (workspace, runtime) = if request.checks.process_id.is_empty() {
        if request.workspace_id.is_empty() {
            return Err(ApiError::invalid("workspaceId required when processId is empty"));
        }
        server.engine.runtime_for(&request.workspace_id).await?
    } else {
        find_process(server, &request.checks.process_id).await?
    };
    ctx.note_scope(workspace.workspace_id(), workspace.project_id());
    Ok(serde_json::to_value(runtime.run_checks(&request.checks).await?).unwrap_or_default())
}

pub async fn save_suggestion(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: AssistBody = decode(&body)?;
    let workspace_id = match find_process(server, &request.process_id).await {
        Ok((workspace, _)) => workspace.workspace_id().to_owned(),
        Err(err) => server.engine.store().process(&request.process_id).ok().flatten().map(|row| row.workspace_id).ok_or(err)?,
    };
    Ok(json!({"suggestion": server.engine.save_suggestion(&workspace_id, &request.process_id).await?}))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SaveBody {
    #[serde(flatten)]
    save: SaveRunRequest,
    #[serde(rename = "sessionId")]
    session_id: String,
}

pub async fn save_run(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let request: SaveBody = decode(&body)?;
    if request.save.process_id.is_empty() {
        return Err(ApiError::invalid("processId required"));
    }
    let row = server
        .engine
        .store()
        .process(&request.save.process_id)
        .ok()
        .flatten()
        .ok_or_else(|| ApiError::new(format!("unknown process {:?}", request.save.process_id)))?;
    let workspace = server.engine.workspace(&row.workspace_id)?;
    ctx.note_scope(&row.workspace_id, workspace.project_id());
    ctx.note_args(json!({"processId": request.save.process_id, "action": request.save.action, "app": request.save.app, "mode": request.save.mode, "scope": request.save.scope}));
    let session = if request.session_id.is_empty() { ctx.session.clone() } else { request.session_id.clone() };
    let result = server.engine.save_run(&row.workspace_id, &request.save, Some(session.as_str()).filter(|s| !s.is_empty())).await?;
    let mut out = to_map(&result);
    if result.saved
        && !result.unchanged
        && let Ok(status) = server.engine.gitignore_status(&row.workspace_id)
        && !status.missing.is_empty()
    {
        out.insert("gitignore".into(), serde_json::to_value(status).unwrap_or_default());
    }
    Ok(Value::Object(out))
}

pub async fn gitignore_status(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: AssistBody = decode(&body)?;
    if request.workspace_id.is_empty() {
        return Err(ApiError::invalid("workspaceId required"));
    }
    Ok(serde_json::to_value(server.engine.gitignore_status(&request.workspace_id)?).unwrap_or_default())
}

pub async fn update_gitignore(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let request: AssistBody = decode(&body)?;
    if request.workspace_id.is_empty() {
        return Err(ApiError::invalid("workspaceId required"));
    }
    if !["", "add", "dismiss"].contains(&request.action.as_str()) {
        return Err(ApiError::invalid("action must be add or dismiss"));
    }
    let workspace = server.engine.workspace(&request.workspace_id)?;
    ctx.note_scope(&request.workspace_id, workspace.project_id());
    ctx.note_args(json!({"entries": request.entries, "action": request.action}));
    Ok(server.engine.update_gitignore(&request.workspace_id, &request.entries, request.action == "dismiss")?)
}
