use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use jk_proto::api::{
    Diagnosis, ListResult, ProcessSummary, SaveSuggestion, StartResult, StartWait, StatusResult, WaitForExitResult, WaitForLogResult,
};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use crate::bridge::{Bridge, Scope, UNBOUND_HINT};
use crate::limits::{Limits, clamp_hint};
use crate::session::{Approval, Call};

pub const MAX_START_WAIT_MS: i64 = 600_000;

pub enum Outcome {
    Done(Value),
    Input(Value),
}

pub type Reply = Result<Outcome, String>;

pub struct Tools {
    pub bridge: Arc<Bridge>,
    pub limits: Arc<Limits>,
    pub core: bool,
    pub version: String,
}

pub fn text(args: &Map<String, Value>, key: &str) -> String {
    args.get(key).and_then(Value::as_str).unwrap_or_default().to_owned()
}

pub fn int(args: &Map<String, Value>, key: &str) -> i64 {
    args.get(key).and_then(Value::as_i64).unwrap_or_default()
}

pub fn flag(args: &Map<String, Value>, key: &str) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or_default()
}

pub fn texts(args: &Map<String, Value>, key: &str) -> Vec<String> {
    args.get(key)
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default()
}

fn snake(key: &str) -> String {
    let mut out = String::with_capacity(key.len() + 4);
    for (index, c) in key.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if index > 0 {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

pub fn snake_keys(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = Map::new();
            for (key, item) in &map {
                if key.chars().any(|c| c.is_ascii_uppercase()) {
                    out.entry(snake(key)).or_insert_with(|| item.clone());
                }
            }
            for (key, item) in map {
                if !key.chars().any(|c| c.is_ascii_uppercase()) {
                    out.insert(key, item);
                }
            }
            Value::Object(out)
        }
        other => other,
    }
}

pub fn parse<T: DeserializeOwned + Default>(value: Value) -> T {
    serde_json::from_value(snake_keys(value)).unwrap_or_default()
}

fn done<T: serde::Serialize>(value: &T) -> Reply {
    Ok(Outcome::Done(serde_json::to_value(value).map_err(|err| err.to_string())?))
}

pub fn failed_status(status: &StatusResult) -> bool {
    match status.status.as_str() {
        "failed" | "crashed" => true,
        "exited" | "stopped" => status.exit_code.is_some_and(|code| code != 0),
        _ => status.health == "unhealthy",
    }
}

fn truncate(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_owned(),
    }
}

fn wait_budget(timeout_ms: u64) -> Duration {
    Duration::from_millis(if timeout_ms == 0 { 30_000 } else { timeout_ms }) + Duration::from_secs(15)
}

fn without_workspace(args: &Map<String, Value>) -> Value {
    let mut body = args.clone();
    body.remove("workspace");
    Value::Object(body)
}

impl Tools {
    pub async fn scope(&self, call: &Call, workspace: &str) -> Result<Scope, String> {
        if !workspace.is_empty() {
            return self.bridge.resolve(workspace).await;
        }
        if let Some(scope) = self.bridge.scope() {
            return Ok(scope);
        }
        if let Some(path) = call.root().await
            && let Ok(scope) = self.bridge.set_workspace(&path).await
        {
            return Ok(scope);
        }
        Err(UNBOUND_HINT.into())
    }

    pub async fn status(&self, id: &str) -> Result<StatusResult, String> {
        let reply = self.bridge.call_for("ProcessService/Get", json!({"processId": id}), Duration::from_secs(10)).await?;
        Ok(parse(reply))
    }

    pub async fn diagnosis(&self, id: &str) -> Option<Diagnosis> {
        let reply = self.bridge.call_for("ProcessService/Diagnose", json!({"processId": id}), Duration::from_secs(15)).await.ok()?;
        let diagnosis: Diagnosis = parse(reply);
        (diagnosis.failing || diagnosis.category != "none").then_some(diagnosis)
    }

    pub async fn suggestion(&self, id: &str) -> Option<SaveSuggestion> {
        let reply = self.bridge.call_for("ProcessService/SaveSuggestion", json!({"processId": id}), Duration::from_secs(10)).await.ok()?;
        let suggestion = reply.get("suggestion").filter(|s| !s.is_null())?;
        serde_json::from_value(suggestion.clone()).ok()
    }

    async fn update_notice(&self) -> String {
        let Ok(status) = self.bridge.call_for("SystemService/GetUpdateStatus", json!({}), Duration::from_secs(10)).await else {
            return String::new();
        };
        if status["pending"] != Value::Bool(true) {
            return String::new();
        }
        format!("{} Tell the user before anything restarts the daemon.", status["notice"].as_str().unwrap_or_default())
    }

    pub async fn wait_for_log(&self, request: Value, timeout_ms: u64) -> Result<WaitForLogResult, String> {
        let reply = self.bridge.call_for("LogService/WaitForLog", request, wait_budget(timeout_ms)).await?;
        Ok(parse(reply))
    }

    pub async fn wait_for_exit(&self, id: &str, timeout_ms: u64) -> Result<WaitForExitResult, String> {
        let reply = self
            .bridge
            .call_for("ProcessService/WaitForExit", json!({"processId": id, "timeoutMs": timeout_ms}), wait_budget(timeout_ms))
            .await?;
        Ok(parse(reply))
    }

    pub async fn dispatch(&self, name: &str, call: &Call) -> Reply {
        let args = &call.args;
        match name {
            "start_process" => self.start(call).await,
            "stop_process" => {
                let id = text(args, "process_id");
                self.bridge.call("ProcessService/Stop", json!({"processId": id})).await?;
                Ok(Outcome::Done(json!({"process_id": id, "status": "stopped"})))
            }
            "restart_process" => {
                let id = text(args, "process_id");
                self.bridge.call("ProcessService/Restart", json!({"processId": id})).await?;
                let status = self.status(&id).await?;
                done(&StartResult {
                    process_id: status.process_id,
                    instance_id: status.instance_id,
                    status: status.status,
                    profile: status.profile,
                    command: status.command,
                    args: status.args,
                    workdir: status.workdir,
                    ..StartResult::default()
                })
            }
            "process_status" => {
                let id = text(args, "process_id");
                let status = self.status(&id).await?;
                let mut out = serde_json::to_value(&status).map_err(|err| err.to_string())?;
                if failed_status(&status) {
                    if let Some(diagnosis) = self.diagnosis(&id).await {
                        out["diagnosis"] = json!(diagnosis);
                    }
                } else if let Some(suggestion) = self.suggestion(&id).await {
                    out["save_suggestion"] = json!(suggestion);
                }
                Ok(Outcome::Done(out))
            }
            "list_processes" => self.list(call).await,
            "get_logs" => {
                Ok(Outcome::Done(self.bridge.call_for("LogService/GetLogs", without_workspace(args), Duration::from_secs(15)).await?))
            }
            "clear_logs" => {
                let id = text(args, "process_id");
                self.bridge.call("LogService/ClearLogs", json!({"processId": id, "stream": text(args, "stream")})).await?;
                Ok(Outcome::Done(json!({"process_id": id, "cleared": true})))
            }
            "send_stdin" => {
                let data = text(args, "data");
                self.bridge.call("ProcessService/SendStdin", json!({"processId": text(args, "process_id"), "data": data})).await?;
                Ok(Outcome::Done(json!({"written_bytes": data.len()})))
            }
            "wait_for_log" => self.wait_log(call).await,
            "wait_for_exit" => self.wait_exit(call).await,
            "list_apps" => {
                let scope = self.scope(call, &text(args, "workspace")).await?;
                let config = self.bridge.call("ConfigService/GetConfig", json!({"workspaceId": scope.workspace_id})).await?;
                let mut apps = config["appInfos"].as_array().cloned().unwrap_or_default();
                apps.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
                Ok(Outcome::Done(json!({"apps": apps})))
            }
            "remove_process" => {
                let id = text(args, "process_id");
                self.bridge.call("ProcessService/Remove", json!({"processId": id, "force": flag(args, "force")})).await?;
                Ok(Outcome::Done(json!({"process_id": id, "removed": true})))
            }
            "signal_process" => {
                let id = text(args, "process_id");
                let signal = text(args, "signal");
                self.bridge.call("ProcessService/Signal", json!({"processId": id, "signal": signal})).await?;
                Ok(Outcome::Done(json!({"process_id": id, "signal": signal})))
            }
            "get_process_env" => {
                let body = json!({"processId": text(args, "process_id"), "reveal": flag(args, "reveal"), "live": flag(args, "live")});
                Ok(Outcome::Done(snake_keys(self.bridge.call("ProcessService/GetEnv", body).await?)))
            }
            "open_shell" => self.open_shell(call).await,
            "set_restart_policy" => {
                let id = text(args, "process_id");
                let policy = text(args, "policy");
                self.bridge.call("ProcessService/SetRestartPolicy", json!({"processId": id, "policy": policy})).await?;
                Ok(Outcome::Done(json!({"process_id": id, "restart_policy": policy})))
            }
            "subscribe_events" => {
                let process = text(args, "process_id");
                let workspace = if process.is_empty() {
                    self.scope(call, &text(args, "workspace")).await?.workspace_id
                } else {
                    self.bridge.scope().map(|s| s.workspace_id).unwrap_or_default()
                };
                let body = json!({"sessionId": self.bridge.session(), "workspaceId": workspace, "processId": process, "types": texts(args, "types"), "since": text(args, "since")});
                let reply = self.bridge.call("EventService/Subscribe", body).await?;
                Ok(Outcome::Done(json!({"subscription_id": reply["subscriptionId"]})))
            }
            "get_events" => {
                let id = text(args, "subscription_id");
                let mut reply = self.bridge.call("EventService/Drain", json!({"subscriptionId": id, "limit": int(args, "limit")})).await?;
                if reply["subscription_id"].as_str().is_none_or(str::is_empty) {
                    reply["subscription_id"] = json!(id);
                }
                if !reply["events"].is_array() {
                    reply["events"] = json!([]);
                }
                Ok(Outcome::Done(reply))
            }
            "unsubscribe_events" => {
                let id = text(args, "subscription_id");
                self.bridge.call("EventService/Unsubscribe", json!({"subscriptionId": id})).await?;
                Ok(Outcome::Done(json!({"subscription_id": id, "unsubscribed": true})))
            }
            "runtime_stats" => {
                let scope = self.scope(call, &text(args, "workspace")).await?;
                Ok(Outcome::Done(self.bridge.call("SystemService/GetRuntimeStats", json!({"workspaceId": scope.workspace_id})).await?))
            }
            "get_audit_log" => self.audit(call).await,
            "get_project_info" => self.project_info(call).await,
            "validate_config" => Ok(Outcome::Done(self.bridge.call("ConfigService/Validate", json!({"toml": text(args, "toml")})).await?)),
            "plan_config" => {
                let scope = self.scope(call, &text(args, "workspace")).await?;
                Ok(Outcome::Done(
                    self.bridge.call("ConfigService/Plan", json!({"workspaceId": scope.workspace_id, "toml": text(args, "toml")})).await?,
                ))
            }
            "apply_config" => {
                let scope = self.scope(call, &text(args, "workspace")).await?;
                let body = json!({
                    "projectId": scope.project_id, "layer": "project", "toml": text(args, "toml"),
                    "baseRevision": int(args, "base_revision"), "message": text(args, "message"), "sessionId": self.bridge.session(),
                });
                Ok(Outcome::Done(self.bridge.call("ConfigService/Apply", body).await?))
            }
            "resolve_config_proposal" => self.resolve_proposal(call).await,
            "search_logs" => self.search(call).await,
            "list_sessions" => {
                let scope = self.scope(call, &text(args, "workspace")).await?;
                let reply = self.bridge.call("SessionService/ListSessions", json!({"workspaceId": scope.workspace_id})).await?;
                Ok(Outcome::Done(json!({"sessions": reply["sessions"].as_array().cloned().unwrap_or_default()})))
            }
            "set_workspace" => {
                let scope = self.bridge.set_workspace(&text(args, "path")).await?;
                Ok(Outcome::Done(json!({"workspace_id": scope.workspace_id, "project_id": scope.project_id, "path": scope.path})))
            }
            "list_projects" => {
                let reply = self.bridge.call("ProjectService/ListProjects", json!({"includeWorkspaces": true})).await?;
                let projects: Vec<Value> = reply["projects"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|p| {
                        let paths: Vec<Value> = p["workspaces"].as_array().into_iter().flatten().map(|w| w["path"].clone()).collect();
                        json!({"project_id": p["id"], "name": p["name"], "workspaces": paths})
                    })
                    .collect();
                Ok(Outcome::Done(
                    json!({"projects": projects, "current_workspace": self.bridge.scope().map(|s| s.path).unwrap_or_default()}),
                ))
            }
            "get_errors" => {
                let body = json!({"processId": text(args, "process_id"), "since": text(args, "since"), "baseline": text(args, "baseline"), "limit": int(args, "limit")});
                Ok(Outcome::Done(self.bridge.call_for("ProcessService/GetErrors", body, Duration::from_secs(15)).await?))
            }
            "diagnose_process" => Ok(Outcome::Done(
                self.bridge
                    .call_for("ProcessService/Diagnose", json!({"processId": text(args, "process_id")}), Duration::from_secs(15))
                    .await?,
            )),
            "probe" => self.probe(call).await,
            "run_checks" => {
                let process = text(args, "process_id");
                let workspace =
                    if process.is_empty() { self.scope(call, &text(args, "workspace")).await?.workspace_id } else { String::new() };
                let mut body = without_workspace(args);
                body["workspaceId"] = json!(workspace);
                Ok(Outcome::Done(self.bridge.call_for("ProcessService/RunChecks", body, Duration::from_secs(300)).await?))
            }
            "save_run_config" => {
                let mut body = without_workspace(args);
                body["sessionId"] = json!(self.bridge.session());
                Ok(Outcome::Done(self.bridge.call_for("ConfigService/SaveRun", body, Duration::from_secs(20)).await?))
            }
            "update_gitignore" => {
                let scope = self.scope(call, &text(args, "workspace")).await?;
                let body = json!({"workspaceId": scope.workspace_id, "entries": texts(args, "entries"), "action": text(args, "action")});
                Ok(Outcome::Done(self.bridge.call("ConfigService/UpdateGitignore", body).await?))
            }
            "list_credentials" => {
                let scope = self.scope(call, &text(args, "workspace")).await?;
                let mut reply = self.bridge.call("CredentialService/List", json!({"workspaceId": scope.workspace_id})).await?;
                if !reply["profiles"].is_array() {
                    reply["profiles"] = json!([]);
                }
                Ok(Outcome::Done(reply))
            }
            "credential_proxy" => self.credential_proxy(call).await,
            "verify_change" => Ok(Outcome::Done(crate::verify::run(self, call).await)),
            other => Err(format!("unknown tool {other:?}")),
        }
    }

    async fn start(&self, call: &Call) -> Reply {
        let args = &call.args;
        let timeout = args.get("timeout_ms").and_then(Value::as_i64);
        if timeout.is_some_and(|t| !(0..=MAX_START_WAIT_MS).contains(&t)) {
            return Err(format!("timeout_ms must be between 0 and {MAX_START_WAIT_MS}"));
        }
        let scope = self.scope(call, &text(args, "workspace")).await?;
        let (app, mode) = (text(args, "app"), text(args, "mode"));
        if !mode.is_empty() && app.is_empty() {
            return Err("mode needs app".into());
        }
        let command = text(args, "command");
        let mut argv = Vec::new();
        if !command.is_empty() {
            argv.push(command.clone());
            argv.extend(texts(args, "args"));
        }
        let env: BTreeMap<String, String> =
            texts(args, "env").iter().filter_map(|kv| kv.split_once('=')).map(|(k, v)| (k.to_owned(), v.to_owned())).collect();
        let body = json!({
            "workspaceId": scope.workspace_id, "app": app, "mode": mode, "command": argv, "workdir": text(args, "workdir"),
            "env": env, "envFile": text(args, "env_file"), "lifetime": text(args, "lifetime"), "sessionId": self.bridge.session(),
        });
        let reply = self
            .bridge
            .call("ProcessService/Start", body)
            .await
            .map_err(|err| start_hint(&err, &command, &texts(args, "args"), &text(args, "workdir")))?;
        let id = reply["processId"].as_str().unwrap_or_default().to_owned();
        let mut result = StartResult {
            process_id: id.clone(),
            instance_id: reply["instanceId"].as_str().unwrap_or_default().to_owned(),
            status: reply["status"].as_str().unwrap_or_default().to_owned(),
            command,
            args: texts(args, "args"),
            workdir: text(args, "workdir"),
            app,
            mode,
            ..StartResult::default()
        };
        if let Ok(status) = self.status(&id).await {
            result.status = status.status;
            result.command = status.command;
            result.args = status.args;
            result.workdir = status.workdir;
            result.profile = status.profile;
            result.app = status.app;
            result.mode = status.mode;
        }
        if let Some(timeout) = timeout {
            self.wait_after_start(call, &mut result, u64::try_from(timeout).unwrap_or_default()).await;
            self.annotate_start(&mut result).await;
        }
        done(&result)
    }

    async fn wait_after_start(&self, call: &Call, result: &mut StartResult, timeout_ms: u64) {
        let (effective, clamped) = self.limits.clamp(timeout_ms);
        let progress = call.progress(Duration::from_millis(effective), format!("waiting for {}", result.process_id));
        let started = Instant::now();
        let mut wait = StartWait { mode: "ready".into(), ..StartWait::default() };
        let id = result.process_id.clone();
        match self.wait_for_log(json!({"processId": id, "ready": true, "timeoutMs": effective}), effective).await {
            Err(_) => {
                wait.mode = "exit".into();
                let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                let remaining = effective.saturating_sub(elapsed).max(1);
                if let Ok(exit) = self.wait_for_exit(&id, remaining).await {
                    wait.exited = exit.exited;
                    wait.timeout = exit.timeout;
                    wait.exit_code = exit.exit_code;
                }
            }
            Ok(found) if found.matched => {
                wait.ready = true;
                wait.line = found.entry.map(|e| e.line).unwrap_or_default();
            }
            Ok(found) => {
                wait.exited = found.exited;
                wait.timeout = found.timeout;
                if found.exited
                    && let Ok(exit) = self.wait_for_exit(&id, 1000).await
                {
                    wait.exit_code = exit.exit_code;
                }
            }
        }
        progress.stop();
        wait.waited_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        if wait.timeout && clamped {
            wait.clamped = true;
            let next = if wait.mode == "exit" { "wait_for_exit(process_id)" } else { "wait_for_log(process_id, ready=true)" };
            wait.hint = clamp_hint(effective, next);
        }
        result.wait = Some(wait);
        if let Ok(status) = self.status(&id).await {
            result.status = status.status;
        }
    }

    async fn annotate_start(&self, result: &mut StartResult) {
        let Some(wait) = &result.wait else { return };
        let failed_exit = wait.exited && wait.exit_code.is_some_and(|c| c != 0);
        let ok_exit = wait.exited && wait.exit_code == Some(0);
        if failed_exit || result.status == "failed" || result.status == "crashed" {
            result.diagnosis = self.diagnosis(&result.process_id).await;
        } else if wait.ready || ok_exit || (wait.timeout && !wait.clamped) {
            result.save_suggestion = self.suggestion(&result.process_id).await;
        }
    }

    async fn list(&self, call: &Call) -> Reply {
        let args = &call.args;
        let scope_name = text(args, "scope");
        let mut items: Vec<Value> = Vec::new();
        match scope_name.as_str() {
            "all" => items = self.list_raw(json!({"allWorkspaces": true})).await?,
            "" | "workspace" => {
                let scope = self.scope(call, &text(args, "workspace")).await?;
                items = self.list_raw(json!({"workspaceId": scope.workspace_id})).await?;
            }
            "project" => {
                let scope = self.scope(call, &text(args, "workspace")).await?;
                let reply = self.bridge.call("ProjectService/ListWorkspaces", json!({"projectId": scope.project_id})).await?;
                for workspace in reply["workspaces"].as_array().into_iter().flatten() {
                    if let Ok(mut more) = self.list_raw(json!({"workspaceId": workspace["id"]})).await {
                        items.append(&mut more);
                    }
                }
            }
            other => return Err(format!("unknown scope {other:?} (want workspace, project or all)")),
        }
        let processes: Vec<ProcessSummary> = items.into_iter().map(parse::<ProcessSummary>).filter(|p| !p.process_id.is_empty()).collect();
        done(&ListResult { processes, update_notice: self.update_notice().await })
    }

    async fn list_raw(&self, body: Value) -> Result<Vec<Value>, String> {
        let reply = self.bridge.call_for("ProcessService/List", body, Duration::from_secs(15)).await?;
        Ok(reply["processes"].as_array().cloned().unwrap_or_default())
    }

    async fn wait_log(&self, call: &Call) -> Reply {
        let args = &call.args;
        let id = text(args, "process_id");
        let (effective, clamped) = self.limits.clamp(u64::try_from(int(args, "timeout_ms")).unwrap_or_default());
        let progress = call.progress(Duration::from_millis(effective), format!("waiting for a log line from {id}"));
        let started = Instant::now();
        let ready = flag(args, "ready");
        let mut body = without_workspace(args);
        body["timeout_ms"] = json!(effective);
        let result = self.wait_for_log(body, effective).await;
        progress.stop();
        let mut result = result?;
        result.waited_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        result.still_running = result.timeout && !result.exited;
        if result.timeout && clamped {
            result.clamped = true;
            result.hint = format!(
                "{} Pass since=\"{}\" so no line printed in between is skipped.",
                clamp_hint(effective, "wait_for_log"),
                result.cursor
            );
        }
        if result.failed {
            result.hint = format!(
                "A fail line appeared before the expected one. Call get_errors(process_id, since=\"{}\") for the grouped errors with file and line.",
                result.start_cursor
            );
        }
        if result.exited && !result.matched {
            match self.status(&id).await {
                Ok(status) if failed_status(&status) => result.diagnosis = self.diagnosis(&id).await,
                _ => result.save_suggestion = self.suggestion(&id).await,
            }
        } else if result.matched && ready {
            result.save_suggestion = self.suggestion(&id).await;
        }
        done(&result)
    }

    async fn wait_exit(&self, call: &Call) -> Reply {
        let args = &call.args;
        let id = text(args, "process_id");
        let (effective, clamped) = self.limits.clamp(u64::try_from(int(args, "timeout_ms")).unwrap_or_default());
        let progress = call.progress(Duration::from_millis(effective), format!("waiting for {id} to exit"));
        let started = Instant::now();
        let result = self.wait_for_exit(&id, effective).await;
        progress.stop();
        let mut result = result?;
        result.waited_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        result.still_running = result.timeout;
        if result.timeout && clamped {
            result.clamped = true;
            result.hint = clamp_hint(effective, "wait_for_exit");
        }
        if result.exited {
            if result.exit_code == Some(0) {
                result.save_suggestion = self.suggestion(&id).await;
            } else {
                result.diagnosis = self.diagnosis(&id).await;
            }
        }
        done(&result)
    }

    async fn open_shell(&self, call: &Call) -> Reply {
        let args = &call.args;
        let process = text(args, "process_id");
        let workspace = if process.is_empty() {
            self.scope(call, &text(args, "workspace")).await?.workspace_id
        } else {
            self.bridge.scope().map(|s| s.workspace_id).unwrap_or_default()
        };
        let body = json!({
            "workspaceId": workspace, "processId": process, "app": text(args, "app"), "pid": int(args, "pid"),
            "shell": text(args, "shell"), "sessionId": self.bridge.session(),
        });
        let reply = self.bridge.call("ProcessService/OpenShell", body).await?;
        let id = reply["processId"].as_str().unwrap_or_default().to_owned();
        let mut result = StartResult {
            process_id: id.clone(),
            instance_id: reply["instanceId"].as_str().unwrap_or_default().to_owned(),
            status: reply["status"].as_str().unwrap_or_default().to_owned(),
            ..StartResult::default()
        };
        if let Ok(status) = self.status(&id).await {
            result.status = status.status;
            result.command = status.command;
            result.args = status.args;
            result.workdir = status.workdir;
            result.profile = status.profile;
        }
        done(&result)
    }

    async fn audit(&self, call: &Call) -> Reply {
        let args = &call.args;
        let scope = self.scope(call, &text(args, "workspace")).await?;
        let lines = match int(args, "lines") {
            n if n <= 0 => 100,
            n => n,
        };
        let contains = text(args, "contains");
        let reply = self.bridge.call("AuditService/ListAudit", json!({"workspaceId": scope.workspace_id, "limit": lines})).await?;
        let mut entries = Vec::new();
        for row in reply["entries"].as_array().into_iter().flatten() {
            let raw_args = row["args"].as_str().unwrap_or_default();
            let tool = row["action"].as_str().unwrap_or_default();
            let result = row["result"].as_str().unwrap_or_default();
            if !contains.is_empty() && !format!("{tool} {raw_args} {result}").contains(&contains) {
                continue;
            }
            let at = row["ts"].as_i64().and_then(rfc3339).unwrap_or_default();
            let caller = row["harness"].as_str().filter(|h| !h.is_empty()).or_else(|| row["sessionId"].as_str()).unwrap_or_default();
            let mut entry = json!({"time": at, "tool": tool, "result": result, "caller": caller, "duration_ms": row["durationMs"].as_i64().unwrap_or_default()});
            if let Ok(Value::Object(parsed)) = serde_json::from_str::<Value>(raw_args) {
                entry["args"] = Value::Object(parsed);
            }
            entries.push(entry);
        }
        Ok(Outcome::Done(json!({"lines": entries.len(), "entries": entries})))
    }

    async fn project_info(&self, call: &Call) -> Reply {
        let args = &call.args;
        let mut base = self.limits.snapshot();
        base["mode"] = json!("daemon");
        base["serverVersion"] = json!(self.version);
        base["toolset"] = json!(if self.core { "core" } else { "full" });
        let workspace = text(args, "workspace");
        let scope = match self.scope(call, &workspace).await {
            Ok(scope) => scope,
            Err(err) if workspace.is_empty() && err == UNBOUND_HINT => {
                base["bound"] = json!(false);
                base["hint"] = json!(UNBOUND_HINT);
                return Ok(Outcome::Done(base));
            }
            Err(err) => return Err(err),
        };
        let project = self.bridge.call("ProjectService/GetProject", json!({"projectId": scope.project_id})).await?;
        let config = self.bridge.call("ConfigService/GetConfig", json!({"workspaceId": scope.workspace_id})).await?;
        let sessions = self
            .bridge
            .call("SessionService/ListSessions", json!({"workspaceId": scope.workspace_id}))
            .await
            .map(|r| r["sessions"].clone())
            .unwrap_or(json!([]));
        for (key, value) in [
            ("projectId", json!(scope.project_id)),
            ("workspaceId", json!(scope.workspace_id)),
            ("workspacePath", json!(scope.path)),
            ("sessionId", json!(self.bridge.session())),
            ("project", project.get("project").cloned().unwrap_or(project.clone())),
            ("configSource", config["configSource"].clone()),
            ("configFormat", config["configFormat"].clone()),
            ("configRevision", config["configRevision"].clone()),
            ("revision", config["revision"].clone()),
            ("pendingProposal", config["pendingProposal"].clone()),
            ("sessions", sessions),
        ] {
            base[key] = value;
        }
        let notice = self.update_notice().await;
        if !notice.is_empty() {
            base["update_notice"] = json!(notice);
        }
        if let Ok(reply) = self.bridge.call("ProjectService/ListNestedProjects", json!({})).await {
            let nested: Vec<Value> = reply["nested"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|n| n["child"]["projectId"] == scope.project_id.as_str() || n["parent"]["projectId"] == scope.project_id.as_str())
                .cloned()
                .collect();
            if !nested.is_empty() {
                base["nested"] = json!(nested);
                base["nested_hint"] = json!(
                    "This project overlaps with another project: the same apps are defined in both and can be started twice. Ask the user to merge them on the web UI's Projects page. Do not start apps from both."
                );
            }
        }
        if let Ok(gitignore) = self.bridge.call("ConfigService/GitignoreStatus", json!({"workspaceId": scope.workspace_id})).await
            && gitignore["missing"].as_array().is_some_and(|m| !m.is_empty())
        {
            base["gitignore"] = gitignore;
        }
        Ok(Outcome::Done(base))
    }

    async fn resolve_proposal(&self, call: &Call) -> Reply {
        let args = &call.args;
        let scope = self.scope(call, &text(args, "workspace")).await?;
        let mut action = text(args, "action");
        if action == "approve" {
            let summary = self
                .bridge
                .call("ConfigService/GetConfig", json!({"workspaceId": scope.workspace_id}))
                .await
                .ok()
                .map(|c| c["pendingProposal"]["summary"].to_string())
                .filter(|s| s != "null")
                .unwrap_or_default();
            let schema = json!({"type": "object", "required": ["decision"], "properties": {"decision": {"type": "string", "enum": ["approve", "dismiss"], "description": "approve applies the proposal; dismiss discards it"}}});
            match call.approve("confirm", format!("jack-ketch: approve the pending config proposal? {summary}"), schema).await {
                Approval::Unsupported => {}
                Approval::Pending(requests) => return Ok(Outcome::Input(requests)),
                Approval::Answered { accepted: false, action: answer, .. } => {
                    return Ok(Outcome::Done(json!({"resolved": false, "reason": format!("user {answer}")})));
                }
                Approval::Answered { content, .. } => {
                    if content["decision"] == "dismiss" {
                        action = "dismiss".into();
                    }
                }
            }
        }
        let body = json!({"projectId": scope.project_id, "proposalId": text(args, "proposal_id"), "action": action});
        Ok(Outcome::Done(self.bridge.call("ConfigService/ResolveProposal", body).await?))
    }

    async fn search(&self, call: &Call) -> Reply {
        let args = &call.args;
        let ids = texts(args, "process_ids");
        let workspace = if ids.is_empty() {
            self.scope(call, &text(args, "workspace")).await?.workspace_id
        } else {
            self.bridge.scope().map(|s| s.workspace_id).unwrap_or_default()
        };
        let mut body = json!({"workspaceId": workspace, "processIds": ids, "query": text(args, "query"), "regex": flag(args, "regex"), "maxRows": int(args, "max_rows")});
        if flag(args, "case_sensitive") {
            body["caseSensitive"] = json!(true);
        }
        let stream = text(args, "stream");
        if !stream.is_empty() {
            body["streams"] = json!([stream]);
        }
        let level = text(args, "level");
        if !level.is_empty() {
            body["minLevel"] = json!(level);
        }
        let context = int(args, "context_lines");
        if context > 0 {
            body["contextLines"] = json!(context);
        }
        Ok(Outcome::Done(self.bridge.call("LogService/SearchLogs", body).await?))
    }

    async fn probe(&self, call: &Call) -> Reply {
        let args = &call.args;
        let mut body = without_workspace(args);
        let timeout = int(args, "timeout_ms");
        let budget = if timeout <= 0 {
            Duration::from_secs(40)
        } else {
            Duration::from_millis(u64::try_from(timeout).unwrap_or_default()) + Duration::from_secs(20)
        };
        let reply = self.bridge.call_for("ProcessService/Probe", body.clone(), budget).await?;
        if reply["needsConfirmation"] != Value::Bool(true) {
            return Ok(Outcome::Done(reply));
        }
        let reason = reply["reason"].as_str().unwrap_or_default().to_owned();
        let target = if text(args, "tcp").is_empty() { text(args, "url") } else { text(args, "tcp") };
        let method = match text(args, "method").to_uppercase() {
            m if m.is_empty() => "GET".to_owned(),
            m => m,
        };
        let id = text(args, "process_id");
        let message = format!("jack-ketch: allow {method} {target} against process {id}? ({reason})");
        match call.approve("probe", message, approve_schema()).await {
            Approval::Pending(requests) => Ok(Outcome::Input(requests)),
            Approval::Answered { accepted: true, content, .. } if content["approve"] == Value::Bool(true) => {
                body["confirmed"] = json!(true);
                Ok(Outcome::Done(self.bridge.call_for("ProcessService/Probe", body, budget).await?))
            }
            Approval::Answered { .. } => Ok(Outcome::Done(json!({
                "process_id": id, "method": method, "url": text(args, "url"), "error": "the user declined this request",
                "failures": ["declined by the user"], "logs": [], "ok": false, "status": 0, "duration_ms": 0,
            }))),
            Approval::Unsupported => Err(reply["error"].as_str().map_or_else(|| format!("confirmation_required: {reason}"), str::to_owned)),
        }
    }

    async fn credential_proxy(&self, call: &Call) -> Reply {
        let args = &call.args;
        let scope = self.scope(call, &text(args, "workspace")).await?;
        let proxies = |reply: Value| reply["proxies"].as_array().cloned().unwrap_or_default();
        let list = || self.bridge.call("CredentialService/ListProxies", json!({"workspaceId": scope.workspace_id}));
        match text(args, "action").as_str() {
            "" | "list" => return Ok(Outcome::Done(json!({"proxies": proxies(list().await?)}))),
            "stop" => {
                let id = text(args, "id");
                if id.is_empty() {
                    return Err("stop needs the proxy id".into());
                }
                self.bridge.call("CredentialService/StopProxy", json!({"workspaceId": scope.workspace_id, "id": id})).await?;
                let remaining = list().await.map(proxies).unwrap_or_default();
                return Ok(Outcome::Done(json!({"proxies": remaining, "stopped": true})));
            }
            "start" => {}
            other => return Err(format!("unknown action {other:?} (start, stop or list)")),
        }
        let profile = text(args, "profile");
        if profile.is_empty() {
            return Err("start needs profile (see list_credentials)".into());
        }
        let mut body = json!({
            "workspaceId": scope.workspace_id, "profile": profile, "upstream": text(args, "upstream"), "processId": text(args, "process_id"),
            "port": int(args, "port"), "ttlMinutes": int(args, "ttl_minutes"), "label": text(args, "label"), "confirmed": flag(args, "confirmed"),
        });
        let mut reply = self.bridge.call_for("CredentialService/StartProxy", body.clone(), Duration::from_secs(15)).await?;
        if reply["needsConfirmation"] == Value::Bool(true) {
            let reason = reply["reason"].as_str().unwrap_or_default().to_owned();
            let target = match text(args, "upstream") {
                t if t.is_empty() => format!("process {}", text(args, "process_id")),
                t => t,
            };
            let message = format!("jack-ketch: open a local proxy to {target} that attaches credential profile {profile}? ({reason})");
            match call.approve("credential_proxy", message, approve_schema()).await {
                Approval::Pending(requests) => return Ok(Outcome::Input(requests)),
                Approval::Answered { accepted: true, content, .. } if content["approve"] == Value::Bool(true) => {
                    body["confirmed"] = json!(true);
                    reply = self.bridge.call_for("CredentialService/StartProxy", body, Duration::from_secs(15)).await?;
                }
                Approval::Answered { .. } => return Err("the user declined to open the credential proxy".into()),
                Approval::Unsupported => {
                    return Err(reply["error"].as_str().map_or_else(|| format!("confirmation_required: {reason}"), str::to_owned));
                }
            }
        }
        let expires = reply["expires_at"].as_i64().and_then(rfc3339).unwrap_or_default();
        let usage = format!(
            "Send requests to {} instead of the app URL; credential profile {} is attached automatically. It expires at {expires}. Stop it with credential_proxy(action=\"stop\", id={:?}) when finished.",
            reply["url"].as_str().unwrap_or_default(),
            reply["profile"].as_str().unwrap_or_default(),
            reply["id"].as_str().unwrap_or_default(),
        );
        let all = list().await.map(proxies).unwrap_or_default();
        Ok(Outcome::Done(json!({"proxy": reply, "proxies": all, "usage": usage})))
    }
}

fn approve_schema() -> Value {
    json!({"type": "object", "required": ["approve"], "properties": {"approve": {"type": "boolean", "description": "Allow this request"}}})
}

pub fn rfc3339(seconds: i64) -> Option<String> {
    jiff::Timestamp::from_second(seconds).ok().map(|t| t.to_string())
}

fn start_hint(error: &str, command: &str, args: &[String], workdir: &str) -> String {
    let input = jk_diagnose::Input {
        status: "failed".into(),
        start_error: error.to_owned(),
        command: command.to_owned(),
        args: args.to_vec(),
        workdir: workdir.to_owned(),
        ..jk_diagnose::Input::default()
    };
    let diagnosis = jk_diagnose::analyze(&input);
    let many = diagnosis.issues.len() > 1;
    let Some(issue) = diagnosis.issues.iter().find(|issue| !(many && issue.category == jk_diagnose::CAT_START_FAILED)) else {
        return error.to_owned();
    };
    let mut out = format!("{error}\n{}", issue.summary);
    for step in issue.steps.iter().take(3) {
        out.push_str("\n- ");
        out.push_str(step);
    }
    out
}

pub fn truncate_line(text: &str, limit: usize) -> String {
    truncate(text, limit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camel_keys_become_snake_without_overriding_snake_ones() {
        let out = snake_keys(json!({"processId": "a", "process_id": "b", "exitCode": 3, "status": "x"}));
        assert_eq!(out, json!({"process_id": "b", "exit_code": 3, "status": "x"}));
        let status: StatusResult = parse(json!({"processId": "p", "exitCode": 1, "status": "exited", "startedAt": "t"}));
        assert!(failed_status(&status));
        assert_eq!(status.started_at, "t");
    }

    #[test]
    fn timestamps_and_hints() {
        assert_eq!(rfc3339(0).as_deref(), Some("1970-01-01T00:00:00Z"));
        assert_eq!(truncate("héllo", 2), "hé…");
        let hint = start_hint("exec: \"nopenope\": executable file not found in $PATH", "nopenope", &[], "");
        assert!(hint.lines().count() > 1, "{hint}");
    }
}
