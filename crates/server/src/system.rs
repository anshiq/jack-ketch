use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::http::{ApiError, ApiResult, Ctx, decode, snake_key};
use crate::server::Server;

const SETTINGS: [(&str, &str); 4] =
    [("log_level", "\"info\""), ("idle_exit", "\"never\""), ("retention", "\"30d\""), ("suggest_saving_runs", "true")];

pub async fn version(server: &Arc<Server>, _ctx: &Ctx, _body: Value) -> ApiResult {
    Ok(
        json!({"daemonVersion": server.options.version, "apiVersion": "v1", "minClientVersion": "v1", "update": server.engine.update_status()}),
    )
}

pub async fn update_status(server: &Arc<Server>, _ctx: &Ctx, _body: Value) -> ApiResult {
    Ok(serde_json::to_value(server.engine.update_status()).unwrap_or_default())
}

pub async fn ports(server: &Arc<Server>, _ctx: &Ctx, _body: Value) -> ApiResult {
    Ok(serde_json::to_value(server.engine.ports()).unwrap_or_default())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct KillBody {
    port: u16,
    pid: u32,
    force: bool,
}

pub async fn kill_port_holder(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let request: KillBody = decode(&body)?;
    ctx.note_args(json!({"port": request.port, "pid": request.pid, "force": request.force}));
    server.engine.kill_port_holder(request.port, request.pid, request.force)?;
    Ok(json!({"signalled": true}))
}

pub async fn health(server: &Arc<Server>, _ctx: &Ctx, _body: Value) -> ApiResult {
    let uptime = server.started.elapsed();
    Ok(json!({
        "healthy": true, "status": "ready",
        "uptimeMs": uptime.as_millis() as u64, "uptimeSeconds": uptime.as_secs(),
        "version": server.options.version, "socketPath": server.socket_path().display().to_string(),
        "dataDir": server.engine.data_dir().display().to_string(), "tcpAddr": server.tcp_addr(),
    }))
}

fn dir_size(root: &Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            match entry.metadata() {
                Ok(meta) if meta.is_dir() => stack.push(entry.path()),
                Ok(meta) => total += meta.len(),
                Err(_) => {}
            }
        }
    }
    total
}

pub fn log_disk_bytes(server: &Server) -> u64 {
    dir_size(&server.engine.data_dir().join("logs"))
}

pub async fn stats(server: &Arc<Server>, _ctx: &Ctx, _body: Value) -> ApiResult {
    let projects = server.engine.store().projects().map(|p| p.len()).unwrap_or(0);
    let (mut processes, mut running, mut failed) = (0, 0, 0);
    for workspace in server.engine.loaded_workspaces() {
        let Some(runtime) = workspace.loaded_runtime() else { continue };
        for process in runtime.list().processes {
            processes += 1;
            match process.status.as_str() {
                "running" | "ready" => running += 1,
                "failed" | "crashed" => failed += 1,
                _ => {}
            }
        }
    }
    Ok(json!({
        "projects": projects, "processes": processes, "sessions": server.engine.sessions().count(),
        "processesRunning": running, "processesFailed": failed, "logDiskBytes": log_disk_bytes(server),
        "indexLagSeconds": 0, "uptimeSeconds": server.started.elapsed().as_secs(), "streams": server.stream_counts(),
    }))
}

fn setting_schema() -> Value {
    json!({
        "log_level": {"type": "string", "enum": ["debug", "info", "warn", "error"], "description": "Daemon log verbosity"},
        "idle_exit": {"type": "string", "description": "Stop the daemon after this long with no sessions and no running processes (never, 30m, 2h, 1d)"},
        "retention": {"type": "string", "description": "Event history retention (7d, 30d, 90d). Audit history is kept 90 days."},
        "suggest_saving_runs": {"type": "boolean", "description": "After a run started with a raw command succeeds, suggest saving it as an app mode (the agent asks you first; nothing is saved without your OK)"},
    })
}

pub async fn get_settings(server: &Arc<Server>, _ctx: &Ctx, _body: Value) -> ApiResult {
    let mut settings = Map::new();
    for (key, default) in SETTINGS {
        let fallback: Value = serde_json::from_str(default).unwrap_or(Value::Null);
        let mut value = match server.engine.store().setting(key) {
            Ok(Some(raw)) => serde_json::from_str(&raw).unwrap_or(fallback),
            _ => fallback,
        };
        if key == "suggest_saving_runs"
            && let Some(text) = value.as_str()
        {
            value = json!(text == "true");
        }
        settings.insert(key.to_owned(), value);
    }
    Ok(json!({"settings": settings, "schema": setting_schema()}))
}

fn validate_setting(key: &str, value: &Value) -> ApiResult<()> {
    let text = value.as_str();
    match key {
        "log_level" if !text.is_some_and(|t| ["debug", "info", "warn", "error"].contains(&t)) => {
            Err(ApiError::invalid("log_level must be debug|info|warn|error"))
        }
        "idle_exit" => match text {
            None => Err(ApiError::invalid("idle_exit must be a string")),
            Some("never") => Ok(()),
            Some(t) if jk_engine::parse_retention(t).is_ok() => Ok(()),
            Some(_) => Err(ApiError::invalid("idle_exit must be never or a duration such as 30m, 2h, 1d")),
        },
        "retention" => match text.map(jk_engine::parse_retention) {
            None => Err(ApiError::invalid("retention must be a string")),
            Some(Ok(d)) if d >= Duration::from_secs(3600) => Ok(()),
            Some(_) => Err(ApiError::invalid("retention must be a duration of at least 1h such as 7d or 30d")),
        },
        "suggest_saving_runs" if !value.is_boolean() => Err(ApiError::invalid("suggest_saving_runs must be true or false")),
        _ => Ok(()),
    }
}

pub async fn update_settings(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let Value::Object(raw) = body else { return get_settings(server, ctx, Value::Null).await };
    let mut updates = Vec::new();
    for (key, value) in raw {
        let normalized = snake_key(&key);
        if !SETTINGS.iter().any(|(k, _)| *k == normalized) {
            return Err(ApiError::invalid(format!("unknown setting {key:?}")));
        }
        validate_setting(&normalized, &value)?;
        updates.push((normalized, value));
    }
    for (key, value) in updates {
        server.engine.store().set_setting(&key, &value.to_string())?;
    }
    get_settings(server, ctx, Value::Null).await
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct WorkspaceBody {
    workspace_id: String,
    addr: String,
}

pub async fn runtime_stats(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: WorkspaceBody = decode(&body)?;
    if request.workspace_id.is_empty() {
        return Err(ApiError::invalid("workspaceId required"));
    }
    let (_, runtime) = server.engine.runtime_for(&request.workspace_id).await?;
    Ok(serde_json::to_value(runtime.stats()).unwrap_or_default())
}

pub async fn enable_tcp(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: WorkspaceBody = decode(&body)?;
    let current = server.tcp_addr();
    if !current.is_empty() {
        return Ok(json!({"addr": current, "started": false}));
    }
    let address = if request.addr.is_empty() { "127.0.0.1:7350".to_owned() } else { request.addr };
    let host = address.rsplit_once(':').map(|(h, _)| h.trim_start_matches('[').trim_end_matches(']')).unwrap_or_default();
    if !["127.0.0.1", "localhost", "::1"].contains(&host) {
        return Err(ApiError::invalid("the web listener must bind a loopback address"));
    }
    let bound = server.serve_tcp(&address).map_err(|err| ApiError::new(err.to_string()))?;
    Ok(json!({"addr": bound, "started": true}))
}

pub async fn shutdown(server: &Arc<Server>, _ctx: &Ctx, _body: Value) -> ApiResult {
    server.request_shutdown();
    Ok(json!({"draining": true}))
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct DirectoryBody {
    dir: String,
    prefix: String,
    base_dir: String,
    dirs_only: bool,
    limit: usize,
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

fn expand_home(path: &str) -> PathBuf {
    if path == "~" {
        return home();
    }
    match path.strip_prefix("~/") {
        Some(rest) => home().join(rest),
        None => PathBuf::from(path),
    }
}

fn resolve_dir(dir: &str, base: &str) -> PathBuf {
    let dir = expand_home(if dir.is_empty() { "." } else { dir });
    let joined = if dir.is_absolute() {
        dir
    } else {
        let base = if base.is_empty() { home() } else { expand_home(base) };
        let base = if base.is_absolute() { base } else { home().join(base) };
        base.join(dir)
    };
    jk_project::clean(&joined)
}

pub async fn list_directory(_server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: DirectoryBody = decode(&body)?;
    let limit = match request.limit {
        0 => 100,
        n => n.min(500),
    };
    let dir = resolve_dir(&request.dir, &request.base_dir);
    let shown = dir.display().to_string();
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) => return Ok(json!({"dir": shown, "entries": [], "truncated": false, "error": err.to_string()})),
    };
    let prefix = request.prefix.to_lowercase();
    let mut out: Vec<(String, bool)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !prefix.is_empty() && !name.to_lowercase().starts_with(&prefix) {
                return None;
            }
            let is_dir =
                entry.file_type().is_ok_and(|t| t.is_dir()) || (entry.file_type().is_ok_and(|t| t.is_symlink()) && entry.path().is_dir());
            (!request.dirs_only || is_dir).then_some((name, is_dir))
        })
        .collect();
    out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase())));
    let truncated = out.len() > limit;
    out.truncate(limit);
    let entries: Vec<Value> = out.into_iter().map(|(name, is_dir)| json!({"name": name, "isDir": is_dir})).collect();
    Ok(json!({"dir": shown, "entries": entries, "truncated": truncated, "error": ""}))
}
