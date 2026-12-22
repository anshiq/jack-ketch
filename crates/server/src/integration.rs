use std::collections::HashMap;
use std::sync::Arc;

use jk_integrate::{Change, Options, Scope, lookup};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::http::{ApiError, ApiResult, Ctx, decode};
use crate::server::Server;

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct IntegrationBody {
    harness: String,
    scope: String,
    project_path: String,
    workspace_id: String,
    action: String,
}

struct Target {
    harness: String,
    scope: Scope,
    project: String,
    action: String,
}

fn target(server: &Server, ctx: &Ctx, body: &Value) -> ApiResult<Target> {
    let request: IntegrationBody = decode(body)?;
    let scope = Scope::parse(&request.scope).map_err(ApiError::invalid)?;
    let mut project = request.project_path;
    if project.is_empty() && !request.workspace_id.is_empty() {
        project = server
            .engine
            .store()
            .workspace(&request.workspace_id)?
            .map(|w| w.path)
            .ok_or_else(|| ApiError::new(format!("workspace not found: {}", request.workspace_id)))?;
    }
    if !request.harness.is_empty() && lookup(&request.harness).is_none() {
        return Err(ApiError::invalid(format!("unknown agent {:?}", request.harness)));
    }
    ctx.note_args(json!({"harness": request.harness, "scope": scope.as_str(), "projectPath": project, "action": request.action}));
    Ok(Target { harness: request.harness, scope, project, action: request.action })
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, String> + Send + 'static) -> ApiResult<T> {
    tokio::task::spawn_blocking(work).await.map_err(|err| ApiError::new(err.to_string()))?.map_err(ApiError::new)
}

fn summary(changes: &[Change]) -> (String, String, bool) {
    let path = changes.first().map(|c| c.path.clone()).unwrap_or_default();
    let backup = changes.iter().find(|c| !c.backup.is_empty()).map(|c| c.backup.clone()).unwrap_or_default();
    (path, backup, changes.iter().any(|c| c.changed))
}

pub async fn list(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let target = target(server, ctx, &body)?;
    let mut connected: HashMap<String, usize> = HashMap::new();
    for session in server.engine.sessions().list() {
        *connected.entry(session.harness.clone()).or_default() += 1;
    }
    let project = target.project.clone();
    let reports = blocking(move || Ok(jk_integrate::report_all(&project))).await?;
    let harnesses: Vec<Value> = reports
        .iter()
        .map(|report| {
            let mut item = serde_json::to_value(report).unwrap_or_default();
            item["detected"] = json!(report.detection.detected);
            item["version"] = json!(report.detection.version);
            item["evidence"] = json!(report.detection.evidence);
            item["connected"] = json!(connected.get(report.id).copied().unwrap_or(0));
            let user = report.scopes.iter().find(|s| s.scope == Scope::User).map(|s| s.status.as_str()).unwrap_or_default();
            item["mcpGlobal"] = json!(matches!(user, "installed" | "outdated"));
            item["skillsGlobal"] = json!([]);
            item
        })
        .collect();
    Ok(json!({"harnesses": harnesses}))
}

pub async fn preview(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let target = target(server, ctx, &body)?;
    let remove = target.action == "remove";
    let changes = blocking(move || {
        jk_integrate::plan(&target.harness, target.scope, &Options { project_dir: target.project, command: String::new() }, remove)
    })
    .await?;
    let diff = changes.iter().filter(|c| !c.diff.is_empty()).map(|c| c.diff.clone()).collect::<Vec<_>>().join("\n");
    Ok(json!({"changes": changes, "diff": diff}))
}

async fn write(server: &Arc<Server>, ctx: &Ctx, body: Value, remove: bool) -> ApiResult {
    let target = target(server, ctx, &body)?;
    let hint = lookup(&target.harness).map(|h| h.restart_hint).unwrap_or_default();
    let changes = blocking(move || {
        jk_integrate::apply(&target.harness, target.scope, &Options { project_dir: target.project, command: String::new() }, remove)
    })
    .await?;
    let (path, backup, changed) = summary(&changes);
    Ok(json!({"changes": changes, "path": path, "backup": backup, "changed": changed, "restartHint": hint}))
}

pub async fn install(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    write(server, ctx, body, false).await
}

pub async fn remove(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    write(server, ctx, body, true).await
}

pub async fn snippet(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let target = target(server, ctx, &body)?;
    let snippet = blocking(move || {
        jk_integrate::snippet(&target.harness, target.scope, &Options { project_dir: target.project, command: String::new() })
    })
    .await?;
    Ok(serde_json::to_value(snippet).unwrap_or_default())
}

pub async fn verify(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let target = target(server, ctx, &body)?;
    let checks = blocking(move || {
        jk_integrate::verify(&target.harness, target.scope, &Options { project_dir: target.project, command: String::new() })
    })
    .await?;
    let ok = !checks.is_empty() && checks.iter().all(|c| c.ok);
    Ok(json!({"ok": ok, "checks": checks}))
}
