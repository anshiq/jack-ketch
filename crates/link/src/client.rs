use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use bytes::Bytes;
use http::header::{CONTENT_TYPE, HOST};
use http::{HeaderName, HeaderValue, Request};
use http_body_util::{BodyExt, Full};
use hyper_util::rt::TokioIo;
use serde_json::Value;

pub const CLIENT_HEADER: &str = "x-jack-ketch-client";
pub const SESSION_HEADER: &str = "x-jack-ketch-session";
pub const HARNESS_HEADER: &str = "x-jack-ketch-harness";

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, thiserror::Error)]
pub enum LinkError {
    #[error("jackketchd not reachable at {socket}: {reason} (run `jack-ketch daemon start`)")]
    Unreachable { socket: String, reason: String },
    #[error("{message}")]
    Api { status: u16, code: Option<String>, message: String },
    #[error("jackketchd {method}: {reason}")]
    Protocol { method: String, reason: String },
    #[error("jackketchd {method}: no answer within {}s", .after.as_secs())]
    Timeout { method: String, after: Duration },
}

impl LinkError {
    pub fn is_unreachable(&self) -> bool {
        matches!(self, Self::Unreachable { .. })
    }

    pub fn code(&self) -> Option<&str> {
        match self {
            Self::Api { code, .. } => code.as_deref(),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub struct Client {
    socket: Arc<PathBuf>,
    headers: Arc<RwLock<Vec<(HeaderName, HeaderValue)>>>,
}

impl Client {
    pub fn new(socket: impl Into<PathBuf>, agent: &str) -> Self {
        let client = Self { socket: Arc::new(socket.into()), headers: Arc::default() };
        client.set_header(CLIENT_HEADER, agent);
        client
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    pub fn set_header(&self, name: &'static str, value: &str) {
        let Ok(value) = HeaderValue::from_str(value) else { return };
        let name = HeaderName::from_static(name);
        let mut headers = self.headers.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        headers.retain(|(existing, _)| *existing != name);
        headers.push((name, value));
    }

    pub async fn call(&self, method: &str, body: Value) -> Result<Value, LinkError> {
        self.call_within(method, body, DEFAULT_TIMEOUT).await
    }

    pub async fn call_within(&self, method: &str, body: Value, timeout: Duration) -> Result<Value, LinkError> {
        match tokio::time::timeout(timeout, self.send(method, body)).await {
            Ok(result) => result,
            Err(_) => Err(LinkError::Timeout { method: method.to_owned(), after: timeout }),
        }
    }

    async fn send(&self, method: &str, body: Value) -> Result<Value, LinkError> {
        let unreachable = |reason: String| LinkError::Unreachable { socket: self.socket.display().to_string(), reason };
        let protocol = |reason: String| LinkError::Protocol { method: method.to_owned(), reason };
        let stream = jk_ipc::connect(self.socket.as_path()).await.map_err(|err| unreachable(err.to_string()))?;
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake(TokioIo::new(stream)).await.map_err(|err| unreachable(err.to_string()))?;
        tokio::spawn(connection);
        let mut request =
            Request::post(format!("/jackketch.v1.{method}")).header(HOST, "jackketchd").header(CONTENT_TYPE, "application/json");
        for (name, value) in self.headers.read().unwrap_or_else(std::sync::PoisonError::into_inner).iter() {
            request = request.header(name, value);
        }
        let payload = serde_json::to_vec(&body).map_err(|err| protocol(err.to_string()))?;
        let request = request.body(Full::new(Bytes::from(payload))).map_err(|err| protocol(err.to_string()))?;
        let response = sender.send_request(request).await.map_err(|err| protocol(err.to_string()))?;
        let status = response.status().as_u16();
        let bytes = response.into_body().collect().await.map_err(|err| protocol(err.to_string()))?.to_bytes();
        let value: Value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()))
        };
        if status == 200 {
            return Ok(value);
        }
        let message = value
            .get("error")
            .and_then(Value::as_str)
            .map_or_else(|| value.as_str().map_or_else(|| value.to_string(), str::to_owned), str::to_owned);
        let code = value.get("code").and_then(Value::as_str).map(str::to_owned);
        Err(LinkError::Api { status, code, message })
    }
}
