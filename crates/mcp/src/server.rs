use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rmcp::ErrorData as McpError;
use rmcp::ServerHandler;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, CompleteRequestParams, CompleteResult, ContentBlock, GetPromptRequestParams,
    GetPromptResponse, InputRequiredResult, ListPromptsResult, ListResourceTemplatesResult, ListResourcesResult, ListToolsResult,
    PaginatedRequestParams, ReadResourceRequestParams, ReadResourceResponse, ServerConfig,
};
use rmcp::service::{Peer, RequestContext, RoleServer};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::OnceCell;

use crate::bridge::Bridge;
use crate::limits::Limits;
use crate::session::Call;
use crate::surface::{conform, exposed, find, surface, validate};
use crate::tools::{Outcome, Tools, text};

const CONNECT_WAIT: Duration = Duration::from_secs(30);
const WEBSITE: &str = "https://github.com/anshiq/jack-ketch";

pub type Connect = std::pin::Pin<Box<dyn Future<Output = Result<Arc<Bridge>, String>> + Send>>;

pub struct Inner {
    pub limits: Arc<Limits>,
    pub core: bool,
    pub version: String,
    pub progress_every: Duration,
    pub tools: OnceCell<Result<Arc<Tools>, String>>,
    pub connect: std::sync::Mutex<Option<Connect>>,
    pub seen: AtomicBool,
}

#[derive(Clone)]
pub struct JackKetch(pub Arc<Inner>);

fn from<T: DeserializeOwned>(value: Value) -> Result<T, McpError> {
    serde_json::from_value(value).map_err(|err| McpError::internal_error(err.to_string(), None))
}

fn failure(message: String) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(message)])
}

impl JackKetch {
    pub async fn tools(&self) -> Result<Arc<Tools>, String> {
        let inner = &self.0;
        let init = async {
            let connect = inner.connect.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
            let bridge = match connect {
                Some(connect) => connect.await?,
                None => return Err("jack-ketch has no daemon connection".to_owned()),
            };
            Ok(Arc::new(Tools { bridge, limits: Arc::clone(&inner.limits), core: inner.core, version: inner.version.clone() }))
        };
        match tokio::time::timeout(CONNECT_WAIT, inner.tools.get_or_init(|| init)).await {
            Ok(result) => result.clone(),
            Err(_) => Err("jack-ketch is still connecting to its daemon; retry in a few seconds".into()),
        }
    }

    fn observe(&self, peer: &Peer<RoleServer>) {
        if self.0.seen.swap(true, Ordering::SeqCst) {
            return;
        }
        let Some(info) = peer.peer_info() else { return };
        let client = &info.client_info;
        let (name, title, version) = (client.name.clone(), client.title.clone().unwrap_or_default(), client.version.clone());
        let changed = self.0.limits.observe(&name, &title, &version);
        let this = self.clone();
        tokio::spawn(async move {
            if let Ok(tools) = this.tools().await {
                tools.bridge.update_client(changed.as_deref(), &name, &version).await;
            }
        });
    }

    async fn run_tool(&self, request: CallToolRequestParams, context: RequestContext<RoleServer>) -> Result<CallToolResponse, McpError> {
        self.observe(&context.peer);
        let Some(tool) = find(&request.name, self.0.core) else {
            return Err(McpError::invalid_params(format!("unknown tool {:?}", request.name.as_ref()), None));
        };
        let args = request.arguments.unwrap_or_default();
        if let Err(err) = validate(tool, &args) {
            return Ok(failure(err).into());
        }
        let tools = match self.tools().await {
            Ok(tools) => tools,
            Err(err) => return Ok(failure(err).into()),
        };
        let name = request.name.to_string();
        tracing::debug!(tool = %name, "tool call");
        let call = Call {
            args,
            inputs: request.input_responses.unwrap_or_default(),
            peer: Some(context.peer.clone()),
            progress_token: context.meta.get_progress_token(),
            progress_every: self.0.progress_every,
        };
        match tools.dispatch(&name, &call).await {
            Ok(Outcome::Done(value)) => {
                let value = match tool.get("outputSchema") {
                    Some(schema) => conform(schema, value),
                    None => value,
                };
                let text = serde_json::to_string(&value).unwrap_or_default();
                let mut result = CallToolResult::success(vec![ContentBlock::text(text)]);
                result.structured_content = Some(value);
                Ok(result.into())
            }
            Ok(Outcome::Input(requests)) => Ok(InputRequiredResult::from_input_requests(from(requests)?).into()),
            Err(err) => Ok(failure(err).into()),
        }
    }

    async fn read(&self, uri: &str) -> Result<Value, McpError> {
        let not_found = || McpError::resource_not_found(format!("resource not found: {uri}"), None);
        let tools = self.tools().await.map_err(|err| McpError::internal_error(err, None))?;
        let json_text = |value: &Value| json!({"contents": [{"uri": uri, "mimeType": "application/json", "text": serde_json::to_string_pretty(value).unwrap_or_default()}]});
        if uri == "jack-ketch://processes" {
            let scope = tools.bridge.scope().ok_or_else(|| McpError::internal_error(crate::bridge::UNBOUND_HINT, None))?;
            let call = Call::plain(serde_json::Map::from_iter([("workspace".to_owned(), json!(scope.path))]));
            return match tools.dispatch("list_processes", &call).await {
                Ok(Outcome::Done(value)) => Ok(json_text(&value)),
                Ok(Outcome::Input(_)) => Err(not_found()),
                Err(err) => Err(McpError::internal_error(err, None)),
            };
        }
        if uri == "jack-ketch://project/config" {
            let scope = tools.bridge.scope().ok_or_else(|| McpError::internal_error(crate::bridge::UNBOUND_HINT, None))?;
            let config = tools
                .bridge
                .call("ConfigService/GetConfig", json!({"workspaceId": scope.workspace_id}))
                .await
                .map_err(|err| McpError::internal_error(err, None))?;
            let toml = config["raw"]["project"].as_str().unwrap_or_default();
            return Ok(json!({"contents": [{"uri": uri, "mimeType": "application/toml", "text": toml}]}));
        }
        let rest = uri.strip_prefix("jack-ketch://processes/").ok_or_else(not_found)?;
        if let Some(id) = rest.strip_suffix("/logs") {
            let logs = tools.bridge.call("LogService/GetLogs", json!({"process_id": id, "lines": 200})).await.map_err(|_| not_found())?;
            let mut text = String::new();
            for entry in logs["entries"].as_array().into_iter().flatten() {
                text.push_str(&format!(
                    "{} [{}] {}\n",
                    entry["timestamp"].as_str().unwrap_or_default(),
                    entry["stream"].as_str().unwrap_or_default(),
                    entry["line"].as_str().unwrap_or_default()
                ));
            }
            return Ok(json!({"contents": [{"uri": uri, "mimeType": "text/plain", "text": text}]}));
        }
        let status = tools.status(rest).await.map_err(|_| not_found())?;
        Ok(json_text(&serde_json::to_value(status).unwrap_or_default()))
    }

    async fn completions(&self, request: &CompleteRequestParams) -> Vec<String> {
        let request = serde_json::to_value(request).unwrap_or_default();
        if request["ref"]["type"] != "ref/prompt" {
            return Vec::new();
        }
        let prefix = request["argument"]["value"].as_str().unwrap_or_default().to_lowercase();
        let Ok(tools) = self.tools().await else { return Vec::new() };
        let tool = match request["argument"]["name"].as_str() {
            Some("app") => "list_apps",
            Some("process_id") => "list_processes",
            _ => return Vec::new(),
        };
        let Ok(Outcome::Done(value)) = tools.dispatch(tool, &Call::plain(serde_json::Map::new())).await else { return Vec::new() };
        let (list, key) = if tool == "list_apps" { (&value["apps"], "name") } else { (&value["processes"], "process_id") };
        let mut values: Vec<String> = list
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| item[key].as_str())
            .filter(|v| v.to_lowercase().starts_with(&prefix))
            .map(str::to_owned)
            .collect();
        values.sort();
        values
    }
}

fn prompt_text(name: &str, args: &serde_json::Map<String, Value>) -> Option<(&'static str, String)> {
    let arg = |key: &str| text(args, key).trim().to_owned();
    Some(match name {
        "start_app" => {
            let app = arg("app");
            let target = if app.is_empty() { "the project's main development server (pick it from list_apps)".to_owned() } else { format!("the app \"{app}\"") };
            ("Start an app", format!("Use the jack-ketch tools to start {target}. First call list_processes and reuse a running instance instead of starting a duplicate. Otherwise call start_process(app=..., timeout_ms=60000). If the result says wait.clamped=true, call wait_for_log(process_id, ready=true) again. If it fails, read get_logs(process_id, stream=\"stderr\", lines=100), explain the cause, fix it, then restart_process and wait again. Report the process_id, the URL or port, and the readiness line."))
        }
        "diagnose" => {
            let id = arg("process_id");
            let target = if id.is_empty() { "the most recently crashed or exited process from list_processes".to_owned() } else { format!("process {id}") };
            ("Diagnose a process", format!("Diagnose {target} with jack-ketch: call process_status, then get_logs(stream=\"stderr\", lines=100), then search_logs for error or exception across the project. Summarize the root cause with the exact log lines, propose a fix, and do not restart anything until the user agrees."))
        }
        "verify" => {
            let change = match arg("change") {
                c if c.is_empty() => "the change you just made".to_owned(),
                c => c,
            };
            let app = arg("app");
            let target = if app.is_empty() { "the app that serves it (list_apps; reuse a running process from list_processes)".to_owned() } else { format!("the app \"{app}\" (reuse a running process from list_processes)") };
            ("Verify at runtime", format!("Show {change} working at runtime with jack-ketch. Start or restart_process {target} and wait_for_log(ready=true). Plan 2-5 concrete interactions that prove the change, including one edge case. For HTTP use probe (path, method, body, expect_status); the result includes the logs the request produced. Ask the user before any non-GET request or a non-local target, and never against production data. For CLIs or scripts use start_process(command=..., timeout_ms=...) and check exit code and output; for workers trigger the job and wait_for_log for its outcome. Report each interaction as expected vs actual with the key log lines. If something fails, call diagnose_process. Finally offer to save the useful probes as checks with save_run_config(checks=[...]) so run_checks can repeat them."))
        }
        "status" => ("Process status", "Call list_processes and, for each running or failed process, process_status. Present a table with process_id, app or command, status, health, pid, ports if known, and the last error line from get_logs(stream=\"stderr\", lines=5) for failed ones.".to_owned()),
        _ => return None,
    })
}

impl ServerHandler for JackKetch {
    fn get_info(&self) -> ServerConfig {
        let value = json!({
            "protocolVersion": rmcp::model::ProtocolVersion::LATEST,
            "capabilities": {"completions": {}, "prompts": {"listChanged": true}, "resources": {"listChanged": true}, "tools": {"listChanged": true}},
            "serverInfo": {"name": "jack-ketch", "title": "jack-ketch", "version": self.0.version, "websiteUrl": WEBSITE},
            "instructions": surface().instructions,
        });
        match serde_json::from_value(value) {
            Ok(info) => info,
            Err(err) => panic!("server info: {err}"),
        }
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        from(json!({"tools": exposed(self.0.core).cloned().collect::<Vec<_>>()}))
    }

    async fn call_tool(&self, request: CallToolRequestParams, context: RequestContext<RoleServer>) -> Result<CallToolResponse, McpError> {
        self.run_tool(request, context).await
    }

    async fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, McpError> {
        from(json!({"prompts": surface().prompts}))
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, McpError> {
        let request = serde_json::to_value(&request).unwrap_or_default();
        let name = request["name"].as_str().unwrap_or_default();
        let args = request["arguments"].as_object().cloned().unwrap_or_default();
        let (description, text) =
            prompt_text(name, &args).ok_or_else(|| McpError::invalid_params(format!("unknown prompt {name:?}"), None))?;
        let result: rmcp::model::GetPromptResult =
            from(json!({"description": description, "messages": [{"role": "user", "content": {"type": "text", "text": text}}]}))?;
        Ok(result.into())
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        from(json!({"resources": surface().resources}))
    }

    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, McpError> {
        from(json!({"resourceTemplates": surface().templates}))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        let value = self.read(&request.uri).await?;
        let result: rmcp::model::ReadResourceResult = from(value)?;
        Ok(result.into())
    }

    async fn complete(&self, request: CompleteRequestParams, _context: RequestContext<RoleServer>) -> Result<CompleteResult, McpError> {
        let values = self.completions(&request).await;
        let total = values.len();
        let shown: Vec<String> = values.into_iter().take(100).collect();
        from(json!({"completion": {"values": shown, "total": total, "hasMore": total > shown.len()}}))
    }
}
