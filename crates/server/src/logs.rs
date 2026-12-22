use std::collections::HashSet;
use std::sync::Arc;

use jk_logs::{Matcher, fts_query, level_at_least, parse_level, parse_time_bound};
use jk_proto::api::{Diagnosis, GetLogsRequest, WaitForLogRequest};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::http::{ApiError, ApiResult, Body, Ctx, decode, stream};
use crate::process::find_process;
use crate::realtime::spawn_stream;
use crate::server::Server;
use crate::system::log_disk_bytes;

pub fn redact_diagnosis(diagnosis: &mut Diagnosis, redactor: &jk_config::Redactor) {
    if redactor.is_empty() {
        return;
    }
    for line in &mut diagnosis.tail {
        *line = redactor.redact(line);
    }
    for issue in &mut diagnosis.issues {
        for line in &mut issue.evidence {
            *line = redactor.redact(line);
        }
    }
}

pub async fn get(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: GetLogsRequest = decode(&body)?;
    if request.process_id.is_empty() {
        return Err("processId required".into());
    }
    let (workspace, runtime) = find_process(server, &request.process_id).await?;
    let mut result = runtime.logs(&request)?;
    let redactor = server.engine.redactor(workspace.workspace_id());
    if !redactor.is_empty() {
        for entry in &mut result.entries {
            entry.line = redactor.redact(&entry.line);
        }
    }
    Ok(serde_json::to_value(result).unwrap_or_default())
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct SearchBody {
    workspace_id: String,
    process_ids: Vec<String>,
    query: String,
    regex: bool,
    case_sensitive: bool,
    streams: Vec<String>,
    min_level: String,
    order: String,
    max_rows: usize,
    context_lines: usize,
    time_from: String,
    time_to: String,
    offset: usize,
    raw_fts: bool,
}

fn stream_allowed(stream: &str, wanted: &[String]) -> bool {
    wanted.iter().any(|w| w == stream || w == "all")
}

fn level_of(line: &str) -> &'static str {
    parse_level(line).map_or("", |l| l.as_str())
}

fn entry_millis(timestamp: &str) -> i64 {
    timestamp.parse::<jiff::Timestamp>().map(|t| t.as_millisecond()).unwrap_or(0)
}

pub async fn search(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: SearchBody = decode(&body)?;
    if request.query.is_empty() {
        return Err("query required".into());
    }
    let matcher = Matcher::compile(&request.query, request.regex, request.case_sensitive)
        .map_err(|err| ApiError::invalid(format!("invalid regex: {err}")))?;
    let mut ids = request.process_ids.clone();
    if ids.is_empty() {
        if request.workspace_id.is_empty() {
            for workspace in server.engine.loaded_workspaces() {
                if let Some(runtime) = workspace.loaded_runtime() {
                    ids.extend(runtime.list().processes.into_iter().map(|p| p.process_id));
                }
            }
        } else if let Ok((_, runtime)) = server.engine.runtime_for(&request.workspace_id).await {
            ids.extend(runtime.list().processes.into_iter().map(|p| p.process_id));
        }
    }
    let max_rows = if request.max_rows == 0 || request.max_rows > 1000 { 200 } else { request.max_rows };
    let from = parse_time_bound(&request.time_from).unwrap_or(0);
    let to = parse_time_bound(&request.time_to).unwrap_or(0);
    let redactor = server.engine.redactor(&request.workspace_id);
    let mut matches: Vec<Value> = Vec::new();
    let mut truncated = false;
    let mut index_error = String::new();
    let mut seen = HashSet::new();
    if !request.workspace_id.is_empty() && !request.regex {
        let path = server.engine.data_dir().join("logs").join(&request.workspace_id).join("index.db");
        let query = if request.raw_fts { request.query.clone() } else { fts_query(&request.query) };
        match jk_logstore::LegacyIndex::open(&path) {
            Ok(Some(index)) => match index.search(&query, &ids, max_rows) {
                Ok((hits, more)) => {
                    truncated |= more;
                    for hit in hits {
                        let line = redactor.redact(&hit.line);
                        if !request.min_level.is_empty() && !level_at_least(&line, &request.min_level) {
                            continue;
                        }
                        let stream = hit.stream.as_str();
                        if !request.streams.is_empty() && !stream_allowed(stream, &request.streams) {
                            continue;
                        }
                        let millis = hit.timestamp_nanos / 1_000_000;
                        if (from > 0 && millis < from) || (to > 0 && millis > to) {
                            continue;
                        }
                        if !seen.insert(format!("{}\0{line}\0{}", hit.process_id, millis / 1000)) {
                            continue;
                        }
                        matches.push(json!({"processId": hit.process_id, "line": line, "stream": stream, "timestamp": hit.timestamp_nanos, "id": 0, "level": level_of(&line), "instanceId": hit.instance_id}));
                    }
                }
                Err(err) => index_error = err.to_string(),
            },
            Ok(None) => {}
            Err(err) => index_error = err.to_string(),
        }
    }
    'outer: for id in &ids {
        let Ok((_, runtime)) = find_process(server, id).await else { continue };
        let Ok(result) = runtime.logs(&GetLogsRequest { process_id: id.clone(), lines: 2000, ..GetLogsRequest::default() }) else {
            continue;
        };
        let instance = runtime.manager().get(id).and_then(|p| p.instance_id()).unwrap_or_default();
        let ring: Vec<_> = result
            .entries
            .into_iter()
            .filter(|e| {
                let millis = entry_millis(&e.timestamp);
                !((from > 0 && millis < from) || (to > 0 && millis > to))
            })
            .collect();
        for (index, entry) in ring.iter().enumerate() {
            if !matcher.matches(&entry.line)
                || (!request.min_level.is_empty() && !level_at_least(&entry.line, &request.min_level))
                || (!request.streams.is_empty() && !stream_allowed(&entry.stream, &request.streams))
            {
                continue;
            }
            let line = redactor.redact(&entry.line);
            if !seen.insert(format!("{id}\0{line}\0{}", entry_millis(&entry.timestamp) / 1000)) {
                continue;
            }
            let mut item = json!({"processId": id, "line": line, "stream": entry.stream, "timestamp": entry.timestamp, "id": entry.id, "level": level_of(&line), "instanceId": instance});
            if request.context_lines > 0 {
                let before: Vec<Value> =
                    ring[index.saturating_sub(request.context_lines)..index].iter().map(|e| json!({"line": e.line, "id": e.id})).collect();
                let after: Vec<Value> =
                    ring.iter().skip(index + 1).take(request.context_lines).map(|e| json!({"line": e.line, "id": e.id})).collect();
                item["context"] = json!({"before": before, "after": after});
            }
            matches.push(item);
            if matches.len() >= max_rows + request.offset {
                truncated = true;
                break 'outer;
            }
        }
    }
    let mut matches: Vec<Value> = matches.into_iter().skip(request.offset).collect();
    if request.order == "desc" {
        matches.reverse();
    }
    let total = matches.len();
    let mut out = json!({"matches": matches, "truncatedScan": truncated, "totalEstimate": total});
    if !index_error.is_empty() {
        out["indexError"] = json!(index_error);
    }
    Ok(out)
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct TailBody {
    workspace_id: String,
    process_ids: Vec<String>,
    backlog: usize,
    contains: String,
    resume: serde_json::Map<String, Value>,
    process_id: String,
    stream: String,
    format: String,
}

pub fn tail(server: Arc<Server>, body: &Value) -> http::Response<Body> {
    let request: TailBody = decode(body).unwrap_or_default();
    let mut params = json!({"workspaceId": request.workspace_id, "processIds": request.process_ids, "backlog": request.backlog, "contains": request.contains});
    if !request.resume.is_empty() {
        params["resume"] = Value::Object(request.resume);
    }
    spawn_stream(server, "logs", params)
}

pub async fn wait(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: WaitForLogRequest = decode(&body)?;
    let (workspace, runtime) = find_process(server, &request.process_id).await?;
    let mut result = runtime.wait_for_log(&request).await?;
    let redactor = server.engine.redactor(workspace.workspace_id());
    if !redactor.is_empty() {
        if let Some(entry) = &mut result.entry {
            entry.line = redactor.redact(&entry.line);
        }
        if let Some(diagnosis) = &mut result.diagnosis {
            redact_diagnosis(diagnosis, &redactor);
        }
    }
    Ok(serde_json::to_value(result).unwrap_or_default())
}

pub async fn clear(server: &Arc<Server>, ctx: &Ctx, body: Value) -> ApiResult {
    let request: TailBody = decode(&body)?;
    let (workspace, runtime) = find_process(server, &request.process_id).await?;
    ctx.note_scope(workspace.workspace_id(), workspace.project_id());
    ctx.note_args(json!({"processId": request.process_id, "stream": request.stream}));
    Ok(serde_json::to_value(runtime.clear_logs(&request.process_id, &request.stream)?).unwrap_or_default())
}

pub async fn export(server: Arc<Server>, body: &Value) -> http::Response<Body> {
    let request: TailBody = decode(body).unwrap_or_default();
    let found = find_process(&server, &request.process_id).await;
    let (workspace, runtime) = match found {
        Ok(found) => found,
        Err(err) => return crate::http::error_response(&err),
    };
    let Some(process) = runtime.manager().get(&request.process_id) else {
        return crate::http::error_response(&ApiError::new(format!("unknown process {:?}", request.process_id)));
    };
    let format = if request.format.is_empty() { "ndjson".to_owned() } else { request.format.clone() };
    let redactor = server.engine.redactor(workspace.workspace_id());
    let entries = process.logs().query(&jk_logs::Query::default()).entries;
    let instance = process.instance_id().unwrap_or_default();
    let (emit, _, response) = stream(false);
    tokio::spawn(async move {
        let mut count = 0;
        for chunk in entries.chunks(100) {
            let mut data = String::new();
            for entry in chunk {
                let line = redactor.redact(&entry.line);
                let timestamp = entry.timestamp.to_string();
                match format.as_str() {
                    "txt" => data.push_str(&line),
                    "json" => data.push_str(&json!({"id": entry.id, "timestamp": timestamp, "stream": entry.stream.as_str(), "line": line, "instanceId": instance}).to_string()),
                    _ => data.push_str(&json!({"line": line, "stream": entry.stream.as_str(), "timestamp": timestamp, "id": entry.id}).to_string()),
                }
                data.push('\n');
                count += 1;
            }
            if emit.emit(json!({"kind": "chunk", "data": data, "format": format})).await.is_err() {
                return;
            }
        }
        let _ = emit.emit(json!({"kind": "done", "lines": count, "format": format})).await;
    });
    response
}

pub async fn stats(server: &Arc<Server>, _ctx: &Ctx, body: Value) -> ApiResult {
    let request: TailBody = decode(&body)?;
    let mut stats = json!({"indexLagSeconds": 0, "source": "ring"});
    if request.process_id.is_empty() {
        stats["totalLines"] = json!(0);
        stats["diskBytes"] = json!(log_disk_bytes(server));
        stats["segmentCount"] = json!(0);
        stats["firstTimestamp"] = json!("");
        stats["lastTimestamp"] = json!("");
        return Ok(stats);
    }
    let (_, runtime) = find_process(server, &request.process_id).await?;
    if let Some(process) = runtime.manager().get(&request.process_id) {
        let stdout = process.logs().count(jk_logs::Stream::Stdout);
        let stderr = process.logs().count(jk_logs::Stream::Stderr);
        let entries = process.logs().query(&jk_logs::Query::default()).entries;
        stats["stdoutLines"] = json!(stdout);
        stats["stderrLines"] = json!(stderr);
        stats["totalLines"] = json!(stdout + stderr);
        stats["firstTimestamp"] = json!(entries.first().map(|e| e.timestamp.to_string()).unwrap_or_default());
        stats["lastTimestamp"] = json!(entries.last().map(|e| e.timestamp.to_string()).unwrap_or_default());
        stats["diskBytes"] = json!(entries.iter().map(|e| e.line.len()).sum::<usize>());
        stats["segmentCount"] = json!(0);
    }
    Ok(stats)
}
