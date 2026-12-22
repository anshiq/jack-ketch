use std::collections::{BTreeMap, HashSet};
use std::net::IpAddr;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use jk_credentials::{
    Active, Escape, STATUS_EMPTY, STATUS_EXPIRED, Scrubber, body_escape, expand_refs, hostname, read_limited, set_cookies,
};
use jk_proto::api::{CheckSpec, LogEntry, ProbeRequest, ProbeResult, RunChecksRequest, RunChecksResult};
use jk_supervisor::{ManagedProcess, procfs};
use regex::{Captures, Regex};
use url::Url;

use crate::assist::STDERR_ERROR;
use crate::error::{Error, Result, invalid};
use crate::runtime::{Runtime, env_list, to_api_entry};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_TIMEOUT: Duration = Duration::from_secs(120);
const DEFAULT_SETTLE: Duration = Duration::from_millis(300);
const MAX_SETTLE: Duration = Duration::from_secs(5);
const DEFAULT_BODY: usize = 16 * 1024;
const MAX_BODY: usize = 256 * 1024;
const MAX_PROBE_LOGS: usize = 200;
const CHECK_SETTLE_MS: u64 = 200;
const KEPT_HEADERS: [&str; 9] = [
    "Content-Type",
    "Content-Length",
    "Location",
    "Set-Cookie",
    "Cache-Control",
    "X-Request-Id",
    "Www-Authenticate",
    "Retry-After",
    "Access-Control-Allow-Origin",
];

static ENV_REF: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\$\{([A-Za-z_][A-Za-z0-9_]*)\}|\$([A-Za-z_][A-Za-z0-9_]*)").expect("valid pattern"));

pub fn loopback_host(host: &str) -> bool {
    let host = host.to_lowercase();
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified())
}

fn safe_method(method: &str) -> bool {
    matches!(method, "GET" | "HEAD" | "OPTIONS")
}

fn env_lookup<'a>(env: &'a [String], key: &str) -> Option<&'a str> {
    env.iter().rev().find_map(|kv| kv.split_once('=').filter(|(k, _)| *k == key).map(|(_, v)| v))
}

pub fn expand_from_env(text: &str, env: &[String]) -> String {
    ENV_REF
        .replace_all(text, |caps: &Captures<'_>| {
            let key = caps.get(1).or_else(|| caps.get(2)).map_or("", |m| m.as_str());
            env_lookup(env, key).map_or_else(|| caps[0].to_owned(), str::to_owned)
        })
        .into_owned()
}

fn expand_credential(active: Option<&Active>, text: &str, escape: Escape) -> Result<String> {
    match active {
        Some(active) => Ok(active.expand(text, escape)?),
        None => match expand_refs(text).first() {
            Some(name) => Err(invalid(format!(
                "the request uses ${{cred:{name}}} but no credential profile is active; pass credential=<profile> (see list_credentials)"
            ))),
            None => Ok(text.to_owned()),
        },
    }
}

fn split_host(address: &str) -> Option<&str> {
    let (host, port) = address.rsplit_once(':')?;
    port.parse::<u16>().ok()?;
    Some(host.trim_start_matches('[').trim_end_matches(']'))
}

enum Gate {
    Confirm(String),
    Block(String),
}

fn credential_gate(active: Option<&Active>, url: &Url, method: &str, preapproved: bool, confirmed: bool) -> Option<Gate> {
    let host = url.host_str().unwrap_or_default();
    let authority = match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    };
    let local = loopback_host(host);
    if let Some(active) = active
        && preapproved
        && !local
    {
        return Some(Gate::Block(format!(
            "credential profile {:?} is not sent to {authority} from a saved check; use probe so the user can approve it",
            active.name()
        )));
    }
    if preapproved || confirmed {
        return None;
    }
    let suffix = active.map(|a| format!(" (credential profile {} would be sent)", a.name())).unwrap_or_default();
    if !local {
        let mut reason = format!("the target {authority} is not on this machine");
        if let Some(active) = active {
            reason.push_str(&format!(" and credential profile {} would be sent to it", active.name()));
        }
        return Some(Gate::Confirm(reason));
    }
    if !safe_method(method) {
        return Some(Gate::Confirm(format!("{method} requests can change data{suffix}")));
    }
    if let Some(active) = active
        && active.environment().to_lowercase().starts_with("prod")
    {
        return Some(Gate::Confirm(format!("credential profile {} is tagged {}", active.name(), active.environment())));
    }
    None
}

fn suggest_check_name(method: &str, url: Option<&Url>, tcp: &str) -> String {
    let Some(url) = url else { return format!("tcp-{}", tcp.replace([':', '.'], "-")) };
    let decoded = percent_encoding::percent_decode_str(url.path()).decode_utf8_lossy();
    let path = decoded.trim_matches('/');
    let path = if path.is_empty() { "root" } else { path };
    let name = path.replace('/', "-").replace(['{', '}', ':'], "");
    if method == "GET" { name } else { format!("{}-{name}", method.to_lowercase()) }
}

fn pick_headers(headers: &HeaderMap) -> BTreeMap<String, String> {
    KEPT_HEADERS
        .iter()
        .filter_map(|name| {
            let value = headers.get(*name)?.to_str().ok()?;
            let value = if *name == "Set-Cookie" { "(set)" } else { value };
            (!value.is_empty()).then(|| ((*name).to_owned(), value.to_owned()))
        })
        .collect()
}

fn scrub_result(result: &mut ProbeResult, scrubber: &Scrubber) {
    if scrubber.is_empty() {
        return;
    }
    result.body = scrubber.scrub(&result.body);
    result.error = scrubber.scrub(&result.error);
    result.url = scrubber.scrub(&result.url);
    result.status_text = scrubber.scrub(&result.status_text);
    result.headers = scrubber.scrub_map(&result.headers);
    for failure in &mut result.failures {
        *failure = scrubber.scrub(failure);
    }
    result.credential_hint = scrubber.scrub(&result.credential_hint);
    if let Some(check) = &mut result.check {
        check.name = scrubber.scrub(&check.name);
        check.url = scrubber.scrub(&check.url);
        check.body = scrubber.scrub(&check.body);
        check.headers = scrubber.scrub_map(&check.headers);
    }
}

fn valid_utf8(data: &[u8]) -> String {
    String::from_utf8_lossy(data).replace('\u{FFFD}', "?")
}

struct HttpCall<'a> {
    request: &'a ProbeRequest,
    env: &'a [String],
    target: &'a Url,
    method: &'a str,
    timeout: Duration,
    max_body: usize,
    start: Instant,
}

impl Runtime {
    fn probe_base(&self, process: &ManagedProcess, port: u32) -> (std::result::Result<String, String>, Vec<u16>) {
        let ports = process.info().pid.map(procfs::listening_ports).unwrap_or_default();
        if port > 0 {
            return (Ok(format!("http://127.0.0.1:{port}")), ports);
        }
        let spec = process.spec();
        if let Some(declared) = env_lookup(&env_list(&spec), "PORT").and_then(|p| p.parse::<u16>().ok()).filter(|p| *p > 0)
            && (ports.is_empty() || ports.contains(&declared))
        {
            return (Ok(format!("http://127.0.0.1:{declared}")), ports);
        }
        if let Some(health) = spec.supervision.health.http.as_deref()
            && let Ok(url) = Url::parse(health)
            && url.host_str().is_some()
        {
            return (Ok(url.origin().ascii_serialization()), ports);
        }
        match ports.first() {
            None => (
                Err("the process is not listening on any TCP port yet; pass port=, a full url, or wait_for_log(ready=true) first".into()),
                ports,
            ),
            Some(first) => (Ok(format!("http://127.0.0.1:{first}")), ports),
        }
    }

    pub fn process_base(&self, id: &str, port: u32) -> Result<Url> {
        let process = self.process(id)?;
        let (base, _) = self.probe_base(&process, port);
        Url::parse(&base.map_err(Error::Invalid)?).map_err(|err| invalid(err.to_string()))
    }

    fn probe_credential(
        &self,
        process: &ManagedProcess,
        request: &ProbeRequest,
        result: &mut ProbeResult,
    ) -> Result<(Option<Active>, Scrubber)> {
        let name = request.credential.trim();
        let wanted = !(name.is_empty() || name.eq_ignore_ascii_case("none"));
        let Some(scope) = self.credentials() else {
            if wanted {
                return Err(invalid("credential profiles are only available when jack-ketch runs through the daemon"));
            }
            return Ok((None, Scrubber::default()));
        };
        if !request.tcp.is_empty() {
            if wanted {
                return Err(invalid("credential profiles apply to HTTP requests, not tcp connects"));
            }
            return Ok((None, scope.scrubber()));
        }
        let app = process.spec().app.clone().unwrap_or_default();
        match scope.resolve(name, &app) {
            Ok(Some(active)) => {
                result.credential = active.name().to_owned();
                let scrubber = active.scrubber();
                Ok((Some(active), scrubber))
            }
            Ok(None) => Ok((None, scope.scrubber())),
            Err(err) if name.is_empty() => {
                result.credential_hint = format!("the default credential profile could not be used: {err}");
                Ok((None, scope.scrubber()))
            }
            Err(err) => Err(err.into()),
        }
    }

    pub async fn probe(&self, request: &ProbeRequest) -> Result<ProbeResult> {
        let process = self.process(&request.process_id)?;
        self.probe_process(&process, request, false).await
    }

    async fn probe_process(&self, process: &ManagedProcess, request: &ProbeRequest, preapproved: bool) -> Result<ProbeResult> {
        let method = match request.method.trim().to_uppercase() {
            m if m.is_empty() => "GET".to_owned(),
            m => m,
        };
        let mut result = ProbeResult { process_id: process.id().to_owned(), ..ProbeResult::default() };
        let timeout = if request.timeout_ms == 0 { DEFAULT_TIMEOUT } else { Duration::from_millis(request.timeout_ms).min(MAX_TIMEOUT) };
        let settle = if request.settle_ms == 0 { DEFAULT_SETTLE } else { Duration::from_millis(request.settle_ms).min(MAX_SETTLE) };
        let max_body = if request.max_body_bytes == 0 || request.max_body_bytes > MAX_BODY { DEFAULT_BODY } else { request.max_body_bytes };
        let env = env_list(&process.spec());
        let (mut active, scrubber) = self.probe_credential(process, request, &mut result)?;
        let mut target = None;
        if request.tcp.is_empty() {
            let mut raw = expand_from_env(request.url.trim(), &env);
            if raw.is_empty() {
                raw = "/".into();
            }
            raw = expand_credential(active.as_ref(), &raw, Escape::Url)?;
            if raw.starts_with('/') || !raw.contains("://") {
                let (base, ports) = self.probe_base(process, request.port);
                result.listening_ports = ports;
                match base {
                    Ok(base) => raw = format!("{base}{}{raw}", if raw.starts_with('/') { "" } else { "/" }),
                    Err(err) => {
                        result.process_status = process.info().status.as_str().to_owned();
                        result.failures = vec![err.clone()];
                        result.error = err;
                        return Ok(result);
                    }
                }
            }
            let url = Url::parse(&raw)
                .ok()
                .filter(|u| u.host_str().is_some_and(|h| !h.is_empty()))
                .ok_or_else(|| invalid(format!("invalid url {:?}", scrubber.scrub(&raw))))?;
            if !matches!(url.scheme(), "http" | "https") {
                return Err(invalid(format!("unsupported scheme {:?} (http or https)", url.scheme())));
            }
            result.method = method.clone();
            result.url = scrubber.scrub(url.as_str());
            match credential_gate(active.as_ref(), &url, &method, preapproved, request.confirmed) {
                Some(Gate::Block(reason)) => {
                    result.failures = vec![reason.clone()];
                    result.error = reason;
                    result.process_status = process.info().status.as_str().to_owned();
                    return Ok(result);
                }
                Some(Gate::Confirm(reason)) => return Err(Error::Confirm(reason)),
                None => {}
            }
            target = Some(url);
        } else {
            result.tcp = expand_from_env(&request.tcp, &env);
            let host = split_host(&result.tcp).ok_or_else(|| invalid(format!("tcp must be host:port: {:?}", result.tcp)))?;
            if !preapproved && !request.confirmed && !loopback_host(host) {
                return Err(Error::Confirm(format!("the target {} is not on this machine", result.tcp)));
            }
        }
        let cursor = process.logs().next_id();
        let start = Instant::now();
        match &target {
            None => {
                let connected = tokio::time::timeout(timeout, tokio::net::TcpStream::connect(result.tcp.as_str())).await;
                result.duration_ms = i64::try_from(start.elapsed().as_millis()).unwrap_or(i64::MAX);
                match connected {
                    Ok(Ok(_)) => result.ok = true,
                    Ok(Err(err)) => {
                        result.error = err.to_string();
                        result.failures.push(format!("connect failed: {err}"));
                    }
                    Err(_) => {
                        result.error = "i/o timeout".into();
                        result.failures.push("connect failed: i/o timeout".into());
                    }
                }
            }
            Some(url) => {
                let call = HttpCall { request, env: &env, target: url, method: &method, timeout, max_body, start };
                self.probe_http(&call, active.as_mut(), &mut result).await?;
            }
        }
        tokio::time::sleep(settle).await;
        let mut entries = process.logs().from(cursor);
        if entries.len() > MAX_PROBE_LOGS {
            entries.drain(..entries.len() - MAX_PROBE_LOGS);
            result.logs_truncated = true;
        }
        result.logs = entries.iter().map(|entry| LogEntry { line: scrubber.scrub(&entry.line), ..to_api_entry(entry) }).collect();
        result.error_logs = entries.iter().filter(|e| e.stream == jk_logs::Stream::Stderr && STDERR_ERROR.is_match(&e.line)).count();
        let status = process.info().status;
        result.process_status = status.as_str().to_owned();
        if !Runtime::is_running(status) {
            result.failures.push(format!("the process is {} after the request", result.process_status));
        }
        if result.ok && target.is_some() {
            if request.expect_status != 0 && result.status != request.expect_status {
                result.failures.push(format!("expected status {}, got {}", request.expect_status, result.status));
            } else if request.expect_status == 0 && result.status >= 400 {
                result.failures.push(format!("status {}", result.status));
            }
            if !request.expect_contains.is_empty() && !result.body.contains(&request.expect_contains) {
                result.failures.push(format!("body does not contain {:?}", request.expect_contains));
            }
        }
        if !result.error.is_empty() && result.listening_ports.is_empty() {
            result.listening_ports = process.info().pid.map(procfs::listening_ports).unwrap_or_default();
        }
        if let Some(active) = &active {
            finish_credential(active, &mut result);
        }
        result.ok = result.ok && result.failures.is_empty();
        let mut check = CheckSpec {
            name: suggest_check_name(&method, target.as_ref(), &result.tcp),
            method: method.clone(),
            expect_status: request.expect_status,
            expect_contains: request.expect_contains.clone(),
            headers: request.headers.clone(),
            body: request.body.clone(),
            credential: active.as_ref().filter(|a| a.explicit()).map(|a| a.name().to_owned()).unwrap_or_default(),
            ..CheckSpec::default()
        };
        if target.is_some() {
            check.url = match request.url.trim() {
                "" => "/".into(),
                url => url.to_owned(),
            };
            if check.expect_status == 0 && result.status > 0 && result.status < 400 {
                check.expect_status = result.status;
            }
            if check.method == "GET" {
                check.method.clear();
            }
        } else {
            check.tcp = request.tcp.clone();
            check.method.clear();
        }
        result.check = Some(check);
        scrub_result(&mut result, &scrubber);
        Ok(result)
    }

    async fn probe_http(&self, call: &HttpCall<'_>, mut active: Option<&mut Active>, result: &mut ProbeResult) -> Result<()> {
        let request = call.request;
        let body = if request.body.is_empty() {
            String::new()
        } else {
            expand_credential(active.as_deref(), &expand_from_env(&request.body, call.env), body_escape(&request.body))?
        };
        let mut headers = HeaderMap::new();
        for (name, value) in &request.headers {
            let value = expand_credential(active.as_deref(), &expand_from_env(value, call.env), Escape::None)?;
            if let (Ok(name), Ok(value)) = (HeaderName::try_from(name.as_str()), HeaderValue::try_from(value)) {
                headers.insert(name, value);
            }
        }
        let trimmed = request.body.trim();
        if !request.body.is_empty() && !headers.contains_key(header::CONTENT_TYPE) && (trimmed.starts_with('{') || trimmed.starts_with('['))
        {
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
        }
        headers.insert(header::USER_AGENT, HeaderValue::from_static("jack-ketch-probe"));
        let client = reqwest::Client::builder()
            .timeout(call.timeout)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|err| invalid(err.to_string()))?;
        let method = http::Method::from_bytes(call.method.as_bytes()).map_err(|err| invalid(format!("invalid method: {err}")))?;
        let origin = Url::parse(&call.target.origin().ascii_serialization()).unwrap_or_else(|_| call.target.clone());
        if let Some(active) = active.as_deref_mut()
            && active.needs_refresh()
        {
            match active.refresh(&origin, &client).await {
                Ok(()) => result.credential_refreshed = true,
                Err(err) => result.failures.push(format!("credential refresh failed: {err}")),
            }
        }
        let send = |active: Option<&Active>| {
            let mut url = call.target.clone();
            let mut headers = headers.clone();
            if let Some(active) = active {
                active.apply(&mut url, &mut headers);
            }
            let mut builder = client.request(method.clone(), url).headers(headers);
            if !request.body.is_empty() {
                builder = builder.body(body.clone());
            }
            builder.send()
        };
        let mut sent = send(active.as_deref()).await;
        if let Ok(response) = &sent
            && response.status() == StatusCode::UNAUTHORIZED
            && !result.credential_refreshed
            && let Some(active) = active.as_deref_mut()
            && active.has_recipe()
        {
            match active.refresh(&origin, &client).await {
                Ok(()) => {
                    result.credential_refreshed = true;
                    sent = send(Some(active)).await;
                }
                Err(err) => result.failures.push(format!("credential refresh failed: {err}")),
            }
        }
        let response = match sent {
            Ok(response) => response,
            Err(err) => {
                result.duration_ms = i64::try_from(call.start.elapsed().as_millis()).unwrap_or(i64::MAX);
                result.error = err.to_string();
                result.failures.push(format!("request failed: {err}"));
                return Ok(());
            }
        };
        let status = response.status();
        let response_headers = response.headers().clone();
        let (mut data, truncated, read_error) = read_limited(response, call.max_body).await;
        if let Some(active) = active {
            active.capture(&hostname(call.target), &set_cookies(&response_headers)).await;
        }
        result.duration_ms = i64::try_from(call.start.elapsed().as_millis()).unwrap_or(i64::MAX);
        result.status = u32::from(status.as_u16());
        result.status_text = format!("{} {}", status.as_u16(), status.canonical_reason().unwrap_or_default()).trim().to_owned();
        result.headers = pick_headers(&response_headers);
        if truncated || data.len() > call.max_body {
            data.truncate(call.max_body);
            result.body_truncated = true;
        }
        result.body_bytes = data.len();
        result.body = valid_utf8(&data);
        if let Some(err) = read_error {
            result.failures.push(format!("reading body: {err}"));
        }
        result.ok = true;
        Ok(())
    }

    fn find_running(&self, app: &str, mode: Option<&str>) -> Option<std::sync::Arc<ManagedProcess>> {
        self.manager()
            .list()
            .into_iter()
            .filter(|process| {
                let spec = process.spec();
                spec.app.as_deref() == Some(app)
                    && mode.is_none_or(|m| spec.mode.as_deref() == Some(m))
                    && Runtime::is_running(process.info().status)
            })
            .max_by_key(|process| process.info().started_at)
    }

    pub async fn run_checks(&self, request: &RunChecksRequest) -> Result<RunChecksResult> {
        let config = self.config();
        let process = if request.process_id.is_empty() {
            if request.app.is_empty() {
                return Err(invalid("run_checks needs process_id, or app (and optionally mode) of a running process"));
            }
            let base = config.apps.get(&request.app).ok_or_else(|| invalid(format!("unknown app {:?}", request.app)))?;
            let mode = base
                .pick_mode(Some(request.mode.as_str()).filter(|m| !m.is_empty()))
                .map_err(|err| invalid(format!("app {:?} {err}", request.app)))?;
            self.find_running(&request.app, mode.as_deref()).ok_or_else(|| {
                invalid(format!("no running process for app {:?} mode {:?}; start it first", request.app, mode.clone().unwrap_or_default()))
            })?
        } else {
            self.process(&request.process_id)?
        };
        let spec = process.spec();
        let (app, mode) = if request.process_id.is_empty() {
            (request.app.clone(), Some(request.mode.clone()).filter(|m| !m.is_empty()))
        } else {
            (spec.app.clone().unwrap_or_default(), spec.mode.clone())
        };
        let (app, mode) = if app.is_empty() { (spec.app.clone().unwrap_or_default(), spec.mode.clone()) } else { (app, mode) };
        if app.is_empty() {
            return Err(invalid(
                "this process was not started from a configured app, so it has no saved checks; save it first (save_run_config) or use probe",
            ));
        }
        let base = config.apps.get(&app).ok_or_else(|| invalid(format!("unknown app {app:?}")))?;
        let resolved = base.resolve_mode(mode.as_deref()).map_err(|err| invalid(format!("app {app:?} {err}")))?;
        let mode = resolved.mode.clone().unwrap_or_default();
        let wanted: HashSet<&str> = request.names.iter().map(String::as_str).collect();
        let mut out =
            RunChecksResult { process_id: process.id().to_owned(), app: app.clone(), mode: mode.clone(), ..RunChecksResult::default() };
        for check in resolved.app.checks().iter().filter(|c| wanted.is_empty() || wanted.contains(c.name.as_str())) {
            let probe = ProbeRequest {
                process_id: process.id().to_owned(),
                method: check.method(),
                url: check.url.clone().unwrap_or_default(),
                tcp: check.tcp.clone().unwrap_or_default(),
                headers: check.headers.clone(),
                body: check.body.clone().unwrap_or_default(),
                expect_status: u32::from(check.expect_status.unwrap_or(0)),
                expect_contains: check.expect_contains.clone().unwrap_or_default(),
                timeout_ms: u64::try_from(check.timeout().as_millis()).unwrap_or(u64::MAX),
                settle_ms: CHECK_SETTLE_MS,
                credential: check.credential.clone().unwrap_or_default(),
                ..ProbeRequest::default()
            };
            let mut result = self.probe_process(&process, &probe, true).await.unwrap_or_else(|err| ProbeResult {
                process_id: process.id().to_owned(),
                error: err.to_string(),
                failures: vec![err.to_string()],
                ..ProbeResult::default()
            });
            result.name = check.name.clone();
            result.check = None;
            if result.ok {
                out.passed += 1;
            } else {
                out.failed += 1;
            }
            out.results.push(result);
        }
        if out.results.is_empty() {
            if !wanted.is_empty() {
                return Err(invalid(format!("no checks named {} on app {app:?} mode {mode:?}", request.names.join(", "))));
            }
            return Err(invalid(format!(
                "app {app:?} mode {mode:?} has no checks yet; probe the endpoints, then save them with save_run_config(checks=[...])"
            )));
        }
        Ok(out)
    }
}

fn finish_credential(active: &Active, result: &mut ProbeResult) {
    active.touch();
    let (status, _) = active.status();
    result.credential_status = status.to_owned();
    if result.status == 401 {
        result.credential_status = "rejected".into();
        result.credential_hint = if result.credential_refreshed {
            format!(
                "credential profile {:?} was rejected (HTTP 401) even after its login recipe ran. Ask the user to check the stored login on the Credentials page of the web UI.",
                active.name()
            )
        } else {
            format!(
                "credential profile {:?} was rejected (HTTP 401). Do not guess or retry other values; ask the user to update it on the Credentials page of the web UI.",
                active.name()
            )
        };
    } else if (status == STATUS_EXPIRED || status == STATUS_EMPTY) && !result.credential_refreshed {
        result.credential_hint =
            format!("credential profile {:?} is {status}; ask the user to update it on the Credentials page of the web UI.", active.name());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers_match_go() {
        assert!(loopback_host("LOCALHOST") && loopback_host("[::1]") && loopback_host("0.0.0.0") && loopback_host("app.localhost"));
        assert!(!loopback_host("10.0.0.1") && !loopback_host("example.com"));
        assert_eq!(
            expand_from_env("http://localhost:$PORT/${BASE}/$MISSING", &["PORT=1".into(), "BASE=api".into(), "PORT=2".into()]),
            "http://localhost:2/api/$MISSING"
        );
        assert_eq!(suggest_check_name("GET", Some(&Url::parse("http://x/api/users/{id}").expect("url")), ""), "api-users-id");
        assert_eq!(suggest_check_name("POST", Some(&Url::parse("http://x/").expect("url")), ""), "post-root");
        assert_eq!(suggest_check_name("GET", None, "localhost:5432"), "tcp-localhost-5432");
        assert_eq!(split_host("[::1]:80"), Some("::1"));
        assert_eq!(valid_utf8(b"ok\xff"), "ok?");
    }
}
