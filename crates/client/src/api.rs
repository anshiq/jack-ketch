use std::rc::Rc;

use futures::stream::{LocalBoxStream, StreamExt};
use jk_proto::{
    AttachMessage, AttachRequest, ListProcessesRequest, OpenShellRequest, OpenShellResponse, Process, SendStdinRequest, TailLogsRequest,
    TailMessage, methods,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::{ApiError, Transport, ndjson};

pub type TailStream = LocalBoxStream<'static, Result<TailMessage, ApiError>>;
pub type AttachStream = LocalBoxStream<'static, Result<AttachMessage, ApiError>>;

#[derive(Clone)]
pub struct Api {
    transport: Rc<dyn Transport>,
}

impl Api {
    pub fn new(transport: impl Transport + 'static) -> Self {
        Self { transport: Rc::new(transport) }
    }

    pub async fn list_processes(&self, request: &ListProcessesRequest) -> Result<Vec<Process>, ApiError> {
        let mut body = self.unary(methods::PROCESS_LIST, request, "process list").await?;
        match body.get_mut("processes").map(Value::take) {
            Some(Value::Array(items)) => items.into_iter().map(Self::process).collect(),
            Some(Value::Null) | None => Ok(Vec::new()),
            Some(other) => Err(ApiError::decode("process list", format!("expected an array of processes, got {other}"))),
        }
    }

    pub async fn tail_logs(&self, request: &TailLogsRequest) -> Result<TailStream, ApiError> {
        self.stream(methods::LOG_TAIL, request, "log tail message").await
    }

    pub async fn attach(&self, request: &AttachRequest) -> Result<AttachStream, ApiError> {
        self.stream(methods::PROCESS_ATTACH, request, "attach message").await
    }

    pub async fn send_stdin(&self, request: &SendStdinRequest) -> Result<(), ApiError> {
        self.unary(methods::PROCESS_SEND_STDIN, request, "stdin result").await.map(drop)
    }

    pub async fn open_shell(&self, request: &OpenShellRequest) -> Result<OpenShellResponse, ApiError> {
        let body = self.unary(methods::PROCESS_OPEN_SHELL, request, "shell").await?;
        typed(body, "shell")
    }

    pub async fn call(&self, method: &'static str, body: Value) -> Result<Value, ApiError> {
        self.unary(method, &body, "response").await
    }

    pub async fn stream_values(
        &self,
        method: &'static str,
        body: Value,
    ) -> Result<LocalBoxStream<'static, Result<Value, ApiError>>, ApiError> {
        let bytes = self.transport.stream(method, encode(&body)?).await?;
        Ok(ndjson::values(bytes))
    }

    pub fn process(value: Value) -> Result<Process, ApiError> {
        typed(value, "process")
    }

    async fn unary(&self, method: &'static str, request: &impl Serialize, what: &str) -> Result<Value, ApiError> {
        let bytes = self.transport.unary(method, encode(request)?).await?;
        if bytes.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&bytes).map_err(|err| ApiError::decode(what, err))
    }

    async fn stream<T: DeserializeOwned + 'static>(
        &self,
        method: &'static str,
        request: &impl Serialize,
        what: &'static str,
    ) -> Result<LocalBoxStream<'static, Result<T, ApiError>>, ApiError> {
        let bytes = self.transport.stream(method, encode(request)?).await?;
        Ok(ndjson::values(bytes).map(move |value| value.and_then(|value| typed(value, what))).boxed_local())
    }
}

fn typed<T: DeserializeOwned>(value: Value, what: &str) -> Result<T, ApiError> {
    serde_json::from_value(value).map_err(|err| ApiError::decode(what, err))
}

fn encode(request: &impl Serialize) -> Result<Vec<u8>, ApiError> {
    serde_json::to_vec(request).map_err(|err| ApiError::decode("request", err))
}
