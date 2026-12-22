use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use jk_engine::{RunOrigin, WorkspaceRuntime, saveable};
use jk_proto::api::{
    OpenShellRequest, ProcessEnvRequest, SetRestartPolicyRequest, SignalProcessRequest, StartRequest, StatusResult, WaitForExitRequest,
};
use jk_runtime::Runtime;
use jk_store::{NewProcess, ProcessRow};
use jk_supervisor::procfs;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::http::{ApiError, ApiResult, Ctx, camel_fields, decode, to_map};
use crate::server::Server;

pub type Found = (Arc<WorkspaceRuntime>, Arc<Runtime>);

pub async fn find_process(server: &Server, id: &str) -> ApiResult<Found> {
    for workspace in server.engine.loaded_workspaces() {
        if let Some(runtime) = workspace.loaded_runtime()
            && runtime.manager().get(id).is_some()
        {
            return Ok((workspace, runtime));
        }
    }
    if let Some(row) = server.engine.store().process(id).ok().flatten() {
        let (workspace, runtime) = server.engine.runtime_for(&row.workspace_id).await?;
        if runtime.manager().get(id).is_some() {
            return Ok((workspace, runtime));
        }
    }
    Err(ApiError::new(format!("unknown process {id:?}")))
}

fn ports(pid: u32) -> Vec<u16> {
    if pid == 0 { Vec::new() } else { procfs::listening_ports(pid) }
}

pub fn process_info(server: &Server, workspace: &WorkspaceRuntime, status: &StatusResult) -> Value {
    let row = server.engine.store().process(&status.process_id).ok().flatten();
    let (app, lifetime, session, origin) = match &row {
        Some(row) => (
            row.app.clone().unwrap_or_default(),
            if row.lifetime.is_empty() { "persistent".to_owned() } else { row.lifetime.clone() },
            row.started_by.clone().unwrap_or_default(),
            Some(RunOrigin::parse(&row.spec_json)),
        ),
        None => (String::new(), String::new(), String::new(), None),
    };
    let mode = if status.mode.is_empty() { origin.as_ref().map(|o| o.saved_mode.clone()).unwrap_or_default() } else { status.mode.clone() };
    json!({
        "id": status.process_id, "processId": status.process_id, "instanceId": status.instance_id, "app": app,
        "workspaceId": workspace.workspace_id(), "projectId": workspace.project_id(),
        "command": status.command, "args": status.args, "workdir": status.workdir, "profile": status.profile,
        "status": status.status, "pid": status.pid, "restarts": status.restarts,
        "health": status.health, "startedAt": status.started_at, "exitedAt": status.exited_at,
        "exitCode": status.exit_code, "exitSignal": "", "restartPolicy": status.restart_policy,
        "stdoutLines": status.stdout_lines, "stderrLines": status.stderr_lines,
        "ports": ports(status.pid), "stale": !app.is_empty() && workspace.is_stale(&app), "loaded": true,
        "lifetime": lifetime, "sessionId": session,
        "mode": mode, "saveable": origin.as_ref().is_some_and(saveable),
    })
}

pub fn store_row_info(workspace_id: &str, project_id: &str, row: &ProcessRow) -> Value {
    let command = RunOrigin::parse(&row.spec_json).command.first().cloned().unwrap_or_default();
    json!({
        "id": row.id, "processId": row.id, "instanceId": "", "app": row.app.clone().unwrap_or_default(),
        "workspaceId": workspace_id, "projectId": project_id,
        "command": command, "args": [], "workdir": "", "profile": "",
        "status": "exited", "pid": 0, "restarts": 0,
        "health": "unknown", "startedAt": null, "exitedAt": null,
        "exitCode": null, "exitSignal": "", "restartPolicy": row.restart_policy,
        "stdoutLines": 0, "stderrLines": 0,
        "ports": [], "stale": false, "loaded": false,
        "lifetime": row.lifetime, "sessionId": row.started_by.clone().unwrap_or_default(),
    })
}

pub fn unloaded_rows(server: &Server) -> Vec<Value> {
    let loaded: HashSet<String> =
        server.engine.loaded_workspaces().iter().filter(|w| w.loaded_runtime().is_some()).map(|w| w.workspace_id().to_owned()).collect();
    let store = server.engine.store();
    let mut out = Vec::new();
    for project in store.projects().unwrap_or_default() {
        for workspace in store.workspaces(&project.id).unwrap_or_default() {
            if loaded.contains(&workspace.id) {
                continue;
            }
            for row in store.processes(&workspace.id).unwrap_or_default() {
                out.push(store_row_info(&workspace.id, &project.id, &row));
            }
        }
    }
    out
}

pub fn workspace_processes(server: &Server, workspace: &WorkspaceRuntime) -> Vec<Value> {
    let Some(runtime) = workspace.loaded_runtime() else { return Vec::new() };
    runtime
        .list()
        .processes
        .iter()
        .filter_map(|p| runtime.status(&p.process_id).ok())
        .map(|status| process_info(server, workspace, &status))
        .collect()
}

pub async fn snapshot(server: &Server, workspace_id: &str, all: bool) -> Vec<Value> {
    let mut out = Vec::new();
    if all || workspace_id.is_empty() {
        let mut seen = HashSet::new();
        for workspace in server.engine.loaded_workspaces() {
            for info in workspace_processes(server, &workspace) {
                if let Some(id) = info["processId"].as_str() {
                    seen.insert(id.to_owned());
                }
                out.push(info);
            }
        }
        out.extend(unloaded_rows(server).into_iter().filter(|row| row["processId"].as_str().is_some_and(|id| !seen.contains(id))));
    } else if let Ok((workspace, _)) = server.engine.runtime_for(workspace_id).await {
        out = workspace_processes(server, &workspace);
    }
    out
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct StartBody {
    workspace_id: String,
    app: String,
    mode: String,
    command: Vec<String>,
    workdir: String,
    env: Value,
    env_file: String,
    lifetime: String,
    pty: bool,
    session_id: String,
    force: bool,
}

fn env_field(raw: &Value) -> Vec<String> {
    match raw {
        Value::Array(items) => items.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect(),
        Value::Object(map) => map.iter().map(|(k, v)| format!("{k}={}", v.as_str().map_or_else(|| v.to_string(), str::to_owned))).collect(),
        _ => Vec::new(),
    }
}

pub async fn record(server: &Server, workspace_id: &str, process_id: &str, app: &str, origin: &RunOrigin, lifetime: &str, session: &str) {
    let json = origin.to_json();
    let store = server.engine.store();
    let lifetime = if lifetime.is_empty() { "persistent" } else { lifetime };
    let new = |lifetime: &str, session: Option<&str>| {
        store.create_process(&NewProcess {
            id: process_id,
            workspace_id,
            app: Some(app).filter(|a| !a.is_empty()),
            spec_json: &json,
            lifetime: Some(lifetime),
            restart_policy: "",
            started_by: session,
            config_rev: None,
        })
    };
    let created = new(lifetime, Some(session).filter(|s| !s.is_empty())).or_else(|_| new("persistent", None));
    if created.is_ok()
        && let Some((_, runtime)) = server.engine.loaded_workspace(workspace_id).and_then(|w| w.loaded_runtime().map(|r| (w, r)))
        && let Ok(status) = runtime.status(process_id)
    {
        let _ = store.create_instance(process_id, Some(i64::from(status.pid)), None, &status.status);
    }
}

pub async fn start(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let request: StartBody = decode(&body)?;
    if request.workspace_id.is_empty() {
        return Err("workspaceId required".into());
    }
    if request.pty {
        return Err(ApiError::invalid("pty is only supported by OpenShell"));
    }
    if !["", "persistent", "session"].contains(&request.lifetime.as_str()) {
        return Err(ApiError::invalid("lifetime must be persistent or session"));
    }
    let (workspace, runtime) = server.engine.runtime_for(&request.workspace_id).await?;
    ctx.note_scope(&request.workspace_id, workspace.project_id());
    let raw_env = env_field(&request.env);
    let env = jk_config::expand_port_templates(&raw_env, |name| server.engine.allocate_port(&request.workspace_id, name, 0))
        .unwrap_or_else(|_| raw_env.clone());
    if !request.app.is_empty() && !request.command.is_empty() {
        return Err(ApiError::invalid("pass either app or command, not both"));
    }
    if !request.mode.is_empty() && request.app.is_empty() {
        return Err(ApiError::invalid("mode needs app"));
    }
    let mut start = StartRequest {
        app: request.app.clone(),
        mode: request.mode.clone(),
        workdir: request.workdir.clone(),
        env,
        env_file: request.env_file.clone(),
        ..StartRequest::default()
    };
    if let Some((command, args)) = request.command.split_first() {
        start.command = command.clone();
        start.args = args.to_vec();
    }
    let session = if request.session_id.is_empty() { ctx.session.clone() } else { request.session_id.clone() };
    if request.lifetime == "session" && session.is_empty() {
        return Err(ApiError::invalid("lifetime session requires a session"));
    }
    ctx.note_args(json!({"app": request.app, "mode": request.mode, "command": request.command, "workdir": request.workdir, "lifetime": request.lifetime}));
    let result = runtime.start(start, request.force).await?;
    let origin = RunOrigin {
        app: request.app.clone(),
        mode: result.mode.clone(),
        command: request.command.clone(),
        workdir: request.workdir.clone(),
        env: raw_env,
        env_file: request.env_file.clone(),
        ..RunOrigin::default()
    };
    record(server, &request.workspace_id, &result.process_id, &request.app, &origin, &request.lifetime, &session).await;
    let lifetime = if request.lifetime.is_empty() { "persistent" } else { request.lifetime.as_str() };
    let mut out = json!({
        "processId": result.process_id, "instanceId": result.instance_id, "status": result.status, "pid": 0,
        "profile": result.profile, "command": result.command, "lifetime": lifetime, "app": result.app, "mode": result.mode,
    });
    if let Ok(status) = runtime.status(&result.process_id) {
        out["pid"] = json!(status.pid);
        out["args"] = json!(status.args);
        out["workdir"] = json!(status.workdir);
        out["process"] = process_info(server, &workspace, &status);
    }
    Ok(out)
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct ProcessBody {
    process_id: String,
    timeout_ms: u64,
    data: String,
    force: bool,
    backlog: usize,
}

fn with_process(mut out: Value, server: &Server, workspace: &WorkspaceRuntime, runtime: &Runtime, id: &str) -> Value {
    if let Ok(status) = runtime.status(id) {
        out["process"] = process_info(server, workspace, &status);
    }
    out
}

pub async fn stop(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let request: ProcessBody = decode(&body)?;
    let (workspace, runtime) = find_process(server, &request.process_id).await?;
    ctx.note_scope(workspace.workspace_id(), workspace.project_id());
    ctx.note_args(json!({"processId": request.process_id}));
    let limit =
        if request.timeout_ms > 0 { Duration::from_millis(request.timeout_ms) + Duration::from_secs(5) } else { Duration::from_secs(30) };
    tokio::time::timeout(limit, runtime.stop(&request.process_id)).await.map_err(|_| ApiError::new("context deadline exceeded"))??;
    Ok(with_process(json!({"processId": request.process_id, "stopped": true}), server, &workspace, &runtime, &request.process_id))
}

pub async fn restart(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let request: ProcessBody = decode(&body)?;
    let (workspace, runtime) = find_process(server, &request.process_id).await?;
    ctx.note_scope(workspace.workspace_id(), workspace.project_id());
    ctx.note_args(json!({"processId": request.process_id}));
    runtime.restart(&request.process_id).await?;
    let mut out = json!({"processId": request.process_id});
    if let Ok(status) = runtime.status(&request.process_id) {
        if !status.app.is_empty() {
            workspace.clear_stale(&status.app);
        }
        out["newInstanceId"] = json!(status.instance_id);
        out["process"] = process_info(server, &workspace, &status);
    }
    Ok(out)
}

pub async fn signal(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let request: SignalProcessRequest = decode(&body)?;
    let (workspace, runtime) = find_process(server, &request.process_id).await?;
    ctx.note_scope(workspace.workspace_id(), workspace.project_id());
    ctx.note_args(json!({"processId": request.process_id, "signal": request.signal}));
    let result = runtime.signal(&request)?;
    let mut out = Value::Object(to_map(&result));
    out["processId"] = json!(request.process_id);
    Ok(with_process(out, server, &workspace, &runtime, &request.process_id))
}

pub async fn send_stdin(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let request: ProcessBody = decode(&body)?;
    let (workspace, runtime) = find_process(server, &request.process_id).await?;
    ctx.note_scope(workspace.workspace_id(), workspace.project_id());
    ctx.note_args(json!({"processId": request.process_id, "bytes": request.data.len()}));
    Ok(serde_json::to_value(runtime.send_stdin(&request.process_id, &request.data)?).unwrap_or_default())
}

pub async fn remove(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let request: ProcessBody = decode(&body)?;
    let (workspace, runtime) = find_process(server, &request.process_id).await?;
    ctx.note_scope(workspace.workspace_id(), workspace.project_id());
    ctx.note_args(json!({"processId": request.process_id, "force": request.force}));
    let result = runtime.remove(&request.process_id, request.force).await?;
    let _ = server.engine.store().remove_process(&request.process_id);
    let mut out = Value::Object(to_map(&result));
    out["removed"] = json!(true);
    Ok(out)
}

pub fn enrich_status(status: &StatusResult, workspace: &WorkspaceRuntime) -> Value {
    let mut out = Value::Object(to_map(status));
    out["workspaceId"] = json!(workspace.workspace_id());
    out["projectId"] = json!(workspace.project_id());
    if status.pid > 0 {
        out["ports"] = json!(ports(status.pid));
    }
    out
}

pub async fn get(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: ProcessBody = decode(&body)?;
    let (workspace, runtime) = find_process(server, &request.process_id).await?;
    Ok(enrich_status(&runtime.status(&request.process_id)?, &workspace))
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct ListBody {
    workspace_id: String,
    all_workspaces: bool,
    filter: String,
}

pub async fn list(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: ListBody = decode(&body)?;
    let collect = |workspace: &WorkspaceRuntime, out: &mut Vec<Value>| {
        let Some(runtime) = workspace.loaded_runtime() else { return };
        for process in runtime.list().processes {
            let Ok(status) = runtime.status(&process.process_id) else { continue };
            if !request.filter.is_empty() && !status.command.contains(&request.filter) && !process.process_id.contains(&request.filter) {
                continue;
            }
            let mut entry = Value::Object(camel_fields(&process));
            entry["id"] = json!(process.process_id);
            entry["workspaceId"] = json!(workspace.workspace_id());
            entry["projectId"] = json!(workspace.project_id());
            out.push(entry);
        }
    };
    let mut out = Vec::new();
    if request.all_workspaces || request.workspace_id.is_empty() {
        for workspace in server.engine.loaded_workspaces() {
            collect(&workspace, &mut out);
        }
        let seen: HashSet<String> = out.iter().filter_map(|e| e["processId"].as_str().map(str::to_owned)).collect();
        out.extend(unloaded_rows(server).into_iter().filter(|row| row["processId"].as_str().is_some_and(|id| !seen.contains(id))));
    } else {
        let workspace = server.engine.workspace(&request.workspace_id)?;
        if workspace.loaded_runtime().is_none() {
            for row in server.engine.store().processes(&request.workspace_id).unwrap_or_default() {
                out.push(store_row_info(&request.workspace_id, workspace.project_id(), &row));
            }
        } else {
            collect(&workspace, &mut out);
        }
    }
    Ok(json!({"processes": out}))
}

pub async fn wait_for_exit(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: WaitForExitRequest = decode(&body)?;
    let (_, runtime) = find_process(server, &request.process_id).await?;
    Ok(serde_json::to_value(runtime.wait_for_exit(&request).await?).unwrap_or_default())
}

pub async fn set_restart_policy(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let request: SetRestartPolicyRequest = decode(&body)?;
    let (workspace, runtime) = find_process(server, &request.process_id).await?;
    ctx.note_scope(workspace.workspace_id(), workspace.project_id());
    ctx.note_args(json!({"processId": request.process_id, "policy": request.policy}));
    let result = runtime.set_restart_policy(&request)?;
    Ok(with_process(Value::Object(to_map(&result)), server, &workspace, &runtime, &request.process_id))
}

pub async fn get_env(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: ProcessEnvRequest = decode(&body)?;
    let (_, runtime) = find_process(server, &request.process_id).await?;
    Ok(serde_json::to_value(runtime.process_env(&request)?).unwrap_or_default())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ShellBody {
    #[serde(flatten)]
    shell: OpenShellRequest,
    #[serde(rename = "workspaceId")]
    workspace_id: String,
    lifetime: String,
    #[serde(rename = "sessionId")]
    session_id: String,
}

pub async fn open_shell(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let request: ShellBody = decode(&body)?;
    let shell = &request.shell;
    ctx.note_args(json!({"processId": shell.process_id, "app": shell.app, "pid": shell.pid, "shell": shell.shell}));
    let (workspace, runtime) = if shell.process_id.is_empty() {
        if request.workspace_id.is_empty() {
            return Err("workspaceId required when process_id is empty".into());
        }
        server.engine.runtime_for(&request.workspace_id).await?
    } else {
        find_process(server, &shell.process_id).await?
    };
    ctx.note_scope(workspace.workspace_id(), workspace.project_id());
    let session = if request.session_id.is_empty() { ctx.session.clone() } else { request.session_id.clone() };
    let lifetime = match (session.is_empty(), request.lifetime.as_str()) {
        (true, _) => "persistent",
        (false, "") => "session",
        (false, other) => other,
    }
    .to_owned();
    let result = runtime.open_shell(shell).await?;
    let origin = RunOrigin { command: vec![result.command.clone()], workdir: result.workdir.clone(), shell: true, ..RunOrigin::default() };
    record(server, workspace.workspace_id(), &result.process_id, "", &origin, &lifetime, &session).await;
    Ok(json!({
        "processId": result.process_id, "instanceId": result.instance_id, "status": result.status,
        "lifetime": lifetime, "command": result.command, "workdir": result.workdir,
    }))
}

struct CpuSample {
    nanos: u64,
    at: Instant,
}

static CPU_SAMPLES: LazyLock<Mutex<HashMap<String, CpuSample>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Default)]
struct Tree {
    rss: u64,
    cpu_nanos: u64,
    threads: u64,
    fds: usize,
    children: usize,
}

struct Stat {
    parent: u32,
    ticks: u64,
    threads: u64,
    rss: u64,
}

fn read_stat(pid: u32, page: u64) -> Option<Stat> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let fields: Vec<&str> = text[text.rfind(')')? + 1..].split_whitespace().collect();
    let number = |i: usize| fields.get(i).and_then(|f| f.parse::<u64>().ok()).unwrap_or(0);
    (fields.len() >= 22).then(|| Stat {
        parent: u32::try_from(number(1)).unwrap_or(0),
        ticks: number(11) + number(12),
        threads: number(17),
        rss: number(21) * page,
    })
}

fn proc_tree(pid: u32) -> Tree {
    if pid == 0 {
        return Tree::default();
    }
    let page = 4096;
    let mut stats: HashMap<u32, Stat> = HashMap::new();
    let mut kids: HashMap<u32, Vec<u32>> = HashMap::new();
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(n) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
        let Some(stat) = read_stat(n, page) else { continue };
        kids.entry(stat.parent).or_default().push(n);
        stats.insert(n, stat);
    }
    if let std::collections::hash_map::Entry::Vacant(slot) = stats.entry(pid) {
        let Some(stat) = read_stat(pid, page) else { return Tree::default() };
        slot.insert(stat);
    }
    let mut out = Tree { children: kids.get(&pid).map_or(0, Vec::len), ..Tree::default() };
    let mut seen = HashSet::new();
    let mut queue = vec![pid];
    while let Some(current) = queue.pop() {
        if !seen.insert(current) {
            continue;
        }
        if let Some(stat) = stats.get(&current) {
            out.rss += stat.rss;
            out.threads += stat.threads;
            out.cpu_nanos += stat.ticks * 10_000_000;
        }
        queue.extend(kids.get(&current).into_iter().flatten());
    }
    out.fds = std::fs::read_dir(format!("/proc/{pid}/fd")).map(|d| d.count()).unwrap_or(0);
    out
}

pub fn usage_payload(process_id: &str, pid: u32, memory: u64, cpu: u64, ports: &[u16]) -> Map<String, Value> {
    let tree = proc_tree(pid);
    let cpu = if cpu == 0 { tree.cpu_nanos } else { cpu };
    let memory = if memory == 0 { tree.rss } else { memory };
    let now = Instant::now();
    let previous = CPU_SAMPLES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(process_id.to_owned(), CpuSample { nanos: cpu, at: now });
    let percent = previous
        .filter(|p| cpu >= p.nanos)
        .map(|p| {
            let seconds = now.duration_since(p.at).as_secs_f64();
            if seconds > 0.0 { (cpu - p.nanos) as f64 / 1e9 / seconds * 100.0 } else { 0.0 }
        })
        .unwrap_or(0.0);
    let value = json!({
        "processId": process_id, "pid": pid,
        "memoryBytes": memory, "cpuNanos": cpu, "cpuPercent": percent,
        "rssBytes": tree.rss, "threads": tree.threads, "openFds": tree.fds,
        "children": tree.children, "ports": ports,
        "at": jiff::Timestamp::now().as_nanosecond(),
    });
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

pub async fn usage_of(server: &Server, id: &str) -> ApiResult<Map<String, Value>> {
    let (_, runtime) = find_process(server, id).await?;
    let process = runtime.manager().get(id).ok_or_else(|| ApiError::new(format!("unknown process {id:?}")))?;
    let usage = process.usage().unwrap_or_default();
    let pid = process.info().pid.unwrap_or(0);
    Ok(usage_payload(id, pid, usage.memory_bytes, usage.cpu_nanos, &ports(pid)))
}

pub async fn resource_usage(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: ProcessBody = decode(&body)?;
    Ok(Value::Object(usage_of(server, &request.process_id).await?))
}

pub fn backlog(body: &Value) -> usize {
    decode::<ProcessBody>(body).map(|b| b.backlog).unwrap_or(0)
}
