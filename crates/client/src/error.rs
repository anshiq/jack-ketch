#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ApiError {
    #[error("cannot reach the daemon at {target}: {reason}")]
    Unreachable { target: String, reason: String },
    #[error("daemon answered HTTP {status} to {method}: {body}")]
    Status { method: String, status: u16, body: String },
    #[error("{method} failed in transit: {reason}")]
    Transport { method: String, reason: String },
    #[error("cannot decode {what}: {reason}")]
    Decode { what: String, reason: String },
}

impl ApiError {
    pub fn decode(what: impl Into<String>, reason: impl ToString) -> Self {
        Self::Decode { what: what.into(), reason: reason.to_string() }
    }

    pub fn transport(method: impl Into<String>, reason: impl ToString) -> Self {
        Self::Transport { method: method.into(), reason: reason.to_string() }
    }

    pub fn message(&self) -> String {
        match self {
            Self::Status { body, .. } => serde_json::from_str::<serde_json::Value>(body)
                .ok()
                .and_then(|v| v.get("error").and_then(serde_json::Value::as_str).map(str::to_owned))
                .unwrap_or_else(|| self.to_string()),
            other => other.to_string(),
        }
    }

    pub fn is_unauthorized(&self) -> bool {
        matches!(self, Self::Status { status: 401, .. })
    }
}
