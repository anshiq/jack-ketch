use std::sync::Arc;
use std::time::Duration;

use jk_proto::api::{ListCredentialsResult, StartCredentialProxyRequest, UpsertCredentialRequest};
use jk_secrets::Backend;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::http::{ApiError, ApiResult, Ctx, decode};
use crate::process::find_process;
use crate::server::Server;

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct CredentialBody {
    workspace_id: String,
    id: String,
    field: String,
    process_id: String,
    upstream: String,
    port: u32,
    profile: Value,
    backend: String,
    confirm: String,
}

fn project_of(server: &Server, ctx: &Ctx, workspace_id: &str) -> ApiResult<String> {
    if workspace_id.is_empty() {
        return Err(ApiError::invalid("workspaceId required"));
    }
    let workspace =
        server.engine.store().workspace(workspace_id)?.ok_or_else(|| ApiError::new(format!("workspace not found: {workspace_id}")))?;
    ctx.note_scope(workspace_id, &workspace.project_id);
    Ok(workspace.project_id)
}

fn keystore_json(server: &Server) -> ApiResult {
    let manager = server.engine.keystore().ok_or_else(|| ApiError::new("the credentials key is managed outside this daemon"))?;
    let status = manager.status();
    let key_missing = !status.key_path.exists() && status.active == "file";
    Ok(json!({
        "backend": status.backend, "active": status.active, "keychainAvailable": status.keychain_available,
        "keychainTool": status.keychain_tool.unwrap_or_default(), "keychainError": status.keychain_error.unwrap_or_default(),
        "keyPath": status.key_path.display().to_string(), "keyMissing": key_missing,
    }))
}

pub async fn list(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let request: CredentialBody = decode(&body)?;
    let project = project_of(server, ctx, &request.workspace_id)?;
    let profiles = server.engine.credentials().list(&project)?;
    let hint = if profiles.is_empty() {
        "No credential profiles yet. Ask the user to add one on the Credentials page of the web UI; the agent can then call probe with credential=<name> without ever seeing the secret.".to_owned()
    } else {
        String::new()
    };
    Ok(serde_json::to_value(ListCredentialsResult { profiles, hint }).unwrap_or_default())
}

pub async fn upsert(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    ctx.require_web("saving credentials")?;
    let request: CredentialBody = decode(&body)?;
    let project = project_of(server, ctx, &request.workspace_id)?;
    let profile: UpsertCredentialRequest = decode(&request.profile)?;
    let names: Vec<&str> = profile.fields.iter().map(|f| f.name.as_str()).collect();
    ctx.note_args(
        json!({"profile": profile.name, "id": profile.id, "fields": names, "default": profile.default, "recipe": profile.recipe.is_some()}),
    );
    Ok(serde_json::to_value(server.engine.credentials().upsert(&project, profile).await?).unwrap_or_default())
}

pub async fn delete(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    ctx.require_web("deleting credentials")?;
    let request: CredentialBody = decode(&body)?;
    let project = project_of(server, ctx, &request.workspace_id)?;
    ctx.note_args(json!({"id": request.id}));
    server.engine.credentials().delete(&project, &request.id)?;
    Ok(json!({"deleted": true}))
}

pub async fn reveal(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    ctx.require_web("revealing credentials")?;
    let request: CredentialBody = decode(&body)?;
    let project = project_of(server, ctx, &request.workspace_id)?;
    ctx.note_args(json!({"id": request.id, "field": request.field}));
    let (_, runtime) = server.engine.runtime_for(&request.workspace_id).await?;
    runtime.check_reveal("reveal_credential", json!({"id": request.id, "field": request.field}))?;
    Ok(json!({"value": server.engine.credentials().reveal(&project, &request.id, &request.field)?}))
}

pub async fn clear_jar(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    ctx.require_web("clearing the cookie jar")?;
    let request: CredentialBody = decode(&body)?;
    let project = project_of(server, ctx, &request.workspace_id)?;
    ctx.note_args(json!({"id": request.id}));
    server.engine.credentials().clear_jar(&project, &request.id).await?;
    Ok(json!({"cleared": true}))
}

async fn base(server: &Server, process_id: &str, upstream: &str, port: u32) -> ApiResult<url::Url> {
    if !upstream.is_empty() {
        let mut url = url::Url::parse(upstream.trim())
            .ok()
            .filter(|u| u.host_str().is_some() && matches!(u.scheme(), "http" | "https"))
            .ok_or_else(|| ApiError::invalid("upstream must be an http(s) URL"))?;
        let path = url.path().trim_end_matches('/').to_owned();
        url.set_path(&path);
        url.set_query(None);
        url.set_fragment(None);
        return Ok(url);
    }
    if process_id.is_empty() {
        return Err(ApiError::invalid("pass processId or upstream"));
    }
    let (_, runtime) = find_process(server, process_id).await?;
    Ok(runtime.process_base(process_id, port)?)
}

pub async fn refresh(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let request: CredentialBody = decode(&body)?;
    let project = project_of(server, ctx, &request.workspace_id)?;
    ctx.note_args(json!({"id": request.id, "processId": request.process_id, "upstream": request.upstream}));
    let loaded = server.engine.credentials().get_by_id(&project, &request.id)?;
    let target = base(server, &request.process_id, &request.upstream, request.port).await?;
    server.engine.credentials().scope(&project).refresh(&loaded.row.name, &target).await.map_err(ApiError::invalid)?;
    let profiles = server.engine.credentials().list(&project)?;
    Ok(profiles
        .into_iter()
        .find(|p| p.id == request.id)
        .map(|p| serde_json::to_value(p).unwrap_or_default())
        .unwrap_or_else(|| json!({"refreshed": true})))
}

pub async fn list_proxies(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let request: CredentialBody = decode(&body)?;
    let project = project_of(server, ctx, &request.workspace_id)?;
    Ok(json!({"proxies": server.engine.proxies().list(&project)}))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct StartProxyBody {
    #[serde(rename = "workspaceId")]
    workspace_id: String,
    #[serde(flatten)]
    proxy: StartCredentialProxyRequest,
}

pub async fn start_proxy(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let request: StartProxyBody = decode(&body)?;
    let project = project_of(server, ctx, &request.workspace_id)?;
    let proxy = &request.proxy;
    ctx.note_args(json!({"profile": proxy.profile, "processId": proxy.process_id, "upstream": proxy.upstream, "ttlMinutes": proxy.ttl_minutes, "confirmed": proxy.confirmed}));
    if proxy.profile.trim().is_empty() {
        return Err(ApiError::invalid("profile required"));
    }
    let target = base(server, &proxy.process_id, &proxy.upstream, proxy.port).await?;
    let host = target.host_str().unwrap_or_default().to_owned();
    let authority = target.port().map_or_else(|| host.clone(), |p| format!("{host}:{p}"));
    if !proxy.confirmed {
        let mut reason =
            format!("this opens a local port that sends {authority} requests with credential profile {} attached", proxy.profile);
        if !jk_runtime::loopback_host(&host) {
            reason = format!("the upstream {authority} is not on this machine; {reason}");
        }
        return Ok(json!({"needsConfirmation": true, "reason": reason, "error": format!("confirmation_required: {reason}")}));
    }
    let ttl = Duration::from_secs(proxy.ttl_minutes * 60);
    Ok(serde_json::to_value(server.engine.proxies().start(&project, &proxy.profile, &target, ttl, &proxy.label).await?).unwrap_or_default())
}

pub async fn stop_proxy(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let request: CredentialBody = decode(&body)?;
    let project = project_of(server, ctx, &request.workspace_id)?;
    ctx.note_args(json!({"id": request.id}));
    server.engine.proxies().stop(&project, &request.id).map_err(|_| ApiError::new(format!("proxy not found: {}", request.id)))?;
    Ok(json!({"stopped": true}))
}

pub async fn get_keystore(server: &Arc<Server>, _ctx: &Ctx, _body: Value) -> ApiResult {
    keystore_json(server)
}

pub async fn set_keystore(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    ctx.require_web("changing the credentials key storage")?;
    let request: CredentialBody = decode(&body)?;
    ctx.note_args(json!({"backend": request.backend}));
    let manager = server.engine.keystore().ok_or_else(|| ApiError::new("the credentials key is managed outside this daemon"))?;
    let backend = Backend::parse(&request.backend).map_err(ApiError::invalid)?;
    manager.set_backend(backend).map_err(ApiError::invalid)?;
    keystore_json(server)
}

pub async fn reset_key(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    ctx.require_web("resetting the credentials key")?;
    let request: CredentialBody = decode(&body)?;
    if request.confirm != "reset" {
        return Err(ApiError::invalid("confirm must be \"reset\""));
    }
    let manager = server.engine.keystore().ok_or_else(|| ApiError::new("the credentials key is managed outside this daemon"))?;
    manager.reset().map_err(|err| ApiError::new(err.to_string()))?;
    let cleared = server.engine.credentials().reset_secrets()?;
    Ok(json!({"profilesCleared": cleared, "keystore": keystore_json(server)?}))
}
