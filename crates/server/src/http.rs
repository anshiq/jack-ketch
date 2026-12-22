use std::convert::Infallible;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Response, StatusCode, header};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::Frame;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;

pub type Body = BoxBody<Bytes, std::io::Error>;

pub const HEARTBEAT: Duration = Duration::from_secs(15);
const STREAM_BUFFER: usize = 1024;

pub fn full(data: impl Into<Bytes>) -> Body {
    Full::new(data.into()).map_err(|never: Infallible| match never {}).boxed()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiError {
    pub message: String,
    pub code: Option<&'static str>,
}

impl ApiError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), code: None }
    }

    pub fn coded(code: &'static str, message: impl Into<String>) -> Self {
        Self { message: message.into(), code: Some(code) }
    }

    pub fn invalid(message: impl std::fmt::Display) -> Self {
        Self::new(format!("invalid_argument: {message}"))
    }

    pub fn code(&self) -> &'static str {
        self.code.unwrap_or_else(|| classify(&self.message))
    }

    pub fn status(&self) -> StatusCode {
        match self.code() {
            "not_found" => StatusCode::NOT_FOUND,
            "stale_revision" => StatusCode::CONFLICT,
            "policy_denied" | "denied" | "permission_denied" => StatusCode::FORBIDDEN,
            "invalid_argument" => StatusCode::BAD_REQUEST,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

pub fn classify(message: &str) -> &'static str {
    let has = |needle: &str| message.contains(needle);
    if has("stale_revision") {
        "stale_revision"
    } else if has("not_found") || has("unknown process") || has("not found") {
        "not_found"
    } else if has("policy_denied") {
        "policy_denied"
    } else if has("permission_denied") {
        "permission_denied"
    } else if has("denied") {
        "denied"
    } else if has("invalid_argument") || has("requires either") || has("required") || has("invalid") || has("unknown layer") {
        "invalid_argument"
    } else {
        "internal"
    }
}

impl From<String> for ApiError {
    fn from(message: String) -> Self {
        Self::new(message)
    }
}

impl From<&str> for ApiError {
    fn from(message: &str) -> Self {
        Self::new(message)
    }
}

impl From<jk_engine::EngineError> for ApiError {
    fn from(err: jk_engine::EngineError) -> Self {
        Self::new(err.0)
    }
}

impl From<jk_runtime::Error> for ApiError {
    fn from(err: jk_runtime::Error) -> Self {
        Self::new(err.to_string())
    }
}

impl From<jk_credentials::CredentialError> for ApiError {
    fn from(err: jk_credentials::CredentialError) -> Self {
        match &err {
            jk_credentials::CredentialError::NotFound(_) | jk_credentials::CredentialError::Key(_) => Self::new(err.to_string()),
            _ => Self::invalid(err),
        }
    }
}

impl From<jk_store::StoreError> for ApiError {
    fn from(err: jk_store::StoreError) -> Self {
        Self::new(err.to_string())
    }
}

pub type ApiResult<T = Value> = Result<T, ApiError>;

pub fn json_response(status: StatusCode, value: &Value) -> Response<Body> {
    let mut text = value.to_string();
    text.push('\n');
    let mut response = Response::new(full(text));
    *response.status_mut() = status;
    response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

pub fn error_response(err: &ApiError) -> Response<Body> {
    json_response(err.status(), &json!({"error": err.message, "code": err.code()}))
}

pub fn plain_error(status: StatusCode, message: &str) -> Response<Body> {
    json_response(status, &json!({"error": message}))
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

fn camel(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    for (index, part) in key.split('_').filter(|p| !p.is_empty()).enumerate() {
        if index == 0 {
            out.push_str(part);
            continue;
        }
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            out.push(first.to_ascii_uppercase());
            out.push_str(chars.as_str());
        }
    }
    out
}

pub fn snake_key(key: &str) -> String {
    snake(key)
}

pub fn camel_fields<T: serde::Serialize>(value: &T) -> Map<String, Value> {
    to_map(value).into_iter().map(|(key, item)| (camel(&key), item)).collect()
}

pub fn normalize_casing(value: Value) -> Value {
    let Value::Object(map) = value else { return value };
    let mut out = map.clone();
    for (key, item) in &map {
        for variant in [snake(key), camel(key)] {
            if variant != *key && !out.contains_key(&variant) {
                out.insert(variant, item.clone());
            }
        }
    }
    Value::Object(out)
}

pub fn decode<T: DeserializeOwned + Default>(body: &Value) -> ApiResult<T> {
    if body.is_null() {
        return Ok(T::default());
    }
    serde_json::from_value(normalize_casing(body.clone())).map_err(ApiError::invalid)
}

pub fn to_map<T: serde::Serialize>(value: &T) -> Map<String, Value> {
    match serde_json::to_value(value) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

#[derive(Default)]
pub struct Scope {
    pub workspace_id: String,
    pub project_id: String,
    pub args: String,
}

pub struct Ctx {
    pub method: String,
    pub session: String,
    pub harness: String,
    pub bearer: String,
    pub via_web: bool,
    pub scope: Mutex<Scope>,
}

impl Ctx {
    pub fn new(method: &str, headers: &HeaderMap, via_web: bool) -> Self {
        let text = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
        let bearer = text("authorization").strip_prefix("Bearer ").map(str::to_owned).unwrap_or_default();
        Self {
            method: method.to_owned(),
            session: text("x-jack-ketch-session"),
            harness: text("x-jack-ketch-harness"),
            bearer,
            via_web,
            scope: Mutex::new(Scope::default()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Scope> {
        self.scope.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn note_scope(&self, workspace_id: &str, project_id: &str) {
        let mut scope = self.lock();
        if !workspace_id.is_empty() {
            scope.workspace_id = workspace_id.to_owned();
        }
        if !project_id.is_empty() {
            scope.project_id = project_id.to_owned();
        }
    }

    pub fn note_args(&self, args: Value) {
        let mut text = args.to_string();
        if text.len() > 2048 {
            let mut cut = 2048;
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            text.truncate(cut);
        }
        self.lock().args = text;
    }

    pub fn scope(&self) -> (String, String, String) {
        let scope = self.lock();
        (scope.workspace_id.clone(), scope.project_id.clone(), scope.args.clone())
    }

    pub fn require_web(&self, what: &str) -> ApiResult<()> {
        if self.via_web {
            return Ok(());
        }
        Err(ApiError::new(format!("policy_denied: {what} is only available from the web UI")))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Closed;

#[derive(Clone)]
pub struct Emitter {
    tx: mpsc::Sender<Value>,
    sub: Option<Arc<str>>,
    dropped: Option<Arc<AtomicU64>>,
}

impl Emitter {
    pub fn direct(tx: mpsc::Sender<Value>) -> Self {
        Self { tx, sub: None, dropped: None }
    }

    pub fn lossy(tx: mpsc::Sender<Value>, sub: &str) -> Self {
        Self { tx, sub: Some(Arc::from(sub)), dropped: Some(Arc::new(AtomicU64::new(0))) }
    }

    pub async fn emit(&self, mut value: Value) -> Result<(), Closed> {
        let (Some(sub), Some(dropped)) = (&self.sub, &self.dropped) else {
            return self.tx.send(value).await.map_err(|_| Closed);
        };
        let missed = dropped.swap(0, Ordering::Relaxed);
        if missed > 0 {
            let gap = json!({"sub": sub.as_ref(), "kind": "gap", "gap": {"dropped": missed, "reason": "slow consumer"}});
            if self.tx.try_send(gap).is_err() {
                dropped.fetch_add(missed, Ordering::Relaxed);
            }
        }
        if let Value::Object(map) = &mut value {
            map.insert("sub".into(), Value::String(sub.to_string()));
        }
        match self.tx.try_send(value) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(_)) => {
                dropped.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
            Err(mpsc::error::TrySendError::Closed(_)) => Err(Closed),
        }
    }

    pub async fn closed(&self) {
        self.tx.closed().await;
    }

    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }
}

pub fn heartbeat_message() -> Value {
    json!({"kind": "heartbeat", "at": jiff::Timestamp::now().as_nanosecond()})
}

pub fn stream(heartbeat: bool) -> (Emitter, mpsc::Sender<Value>, Response<Body>) {
    let (tx, mut rx) = mpsc::channel::<Value>(STREAM_BUFFER);
    if heartbeat {
        let beat = tx.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(HEARTBEAT);
            ticker.tick().await;
            loop {
                tokio::select! {
                    () = beat.closed() => return,
                    _ = ticker.tick() => {
                        if beat.send(heartbeat_message()).await.is_err() {
                            return;
                        }
                    }
                }
            }
        });
    }
    let frames = futures::stream::poll_fn(move |cx| {
        rx.poll_recv(cx).map(|item| {
            item.map(|value| {
                let mut line = value.to_string();
                line.push('\n');
                Ok::<_, std::io::Error>(Frame::data(Bytes::from(line)))
            })
        })
    });
    let mut response = Response::new(BodyExt::boxed(StreamBody::new(frames)));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/x-ndjson"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
    (Emitter::direct(tx.clone()), tx, response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_classify_like_go() {
        assert_eq!(classify("unknown process \"p1\""), "not_found");
        assert_eq!(classify("stale_revision: base 1, latest 2"), "stale_revision");
        assert_eq!(classify("policy_denied: allowed_commands: x"), "policy_denied");
        assert_eq!(classify("workspaceId required"), "invalid_argument");
        assert_eq!(classify("disk on fire"), "internal");
        assert_eq!(ApiError::new("not_found: x").status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn requests_accept_both_casings() {
        #[derive(serde::Deserialize, Default)]
        #[serde(default)]
        struct Request {
            process_id: String,
            #[serde(rename = "workspaceId")]
            workspace_id: String,
        }
        let request: Request = decode(&json!({"processId": "p", "workspace_id": "w"})).expect("decode");
        assert_eq!((request.process_id.as_str(), request.workspace_id.as_str()), ("p", "w"));
        let empty: Request = decode(&Value::Null).expect("null");
        assert!(empty.process_id.is_empty());
        assert_eq!(snake("processId"), "process_id");
        assert_eq!(camel("process_id"), "processId");
    }
}
