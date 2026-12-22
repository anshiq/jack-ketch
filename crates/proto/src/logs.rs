use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogStream {
    #[default]
    Stdout,
    Stderr,
    #[serde(other)]
    Other,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LogLine {
    pub id: u64,
    pub process_id: String,
    pub instance_id: String,
    pub stream: LogStream,
    pub level: String,
    pub line: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LogBatch {
    pub process_id: String,
    pub lines: Vec<LogLine>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct InstanceChange {
    pub process_id: String,
    pub instance_id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LogGap {
    pub process_id: String,
    pub dropped: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum TailMessage {
    Batch(LogBatch),
    Line(LogLine),
    Instance(InstanceChange),
    Gap(LogGap),
    Heartbeat,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TailLogsRequest {
    pub process_ids: Vec<String>,
    pub backlog: u32,
}

impl TailLogsRequest {
    pub fn one(process_id: impl Into<String>, backlog: u32) -> Self {
        Self { process_ids: vec![process_id.into()], backlog }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(json: &str) -> TailMessage {
        serde_json::from_str(json).expect("tail message decodes")
    }

    #[test]
    fn batch_carries_lines() {
        let message = decode(r#"{"kind":"batch","processId":"p","lines":[{"id":3,"stream":"stderr","line":"boom"}]}"#);
        let TailMessage::Batch(batch) = message else { panic!("expected batch") };
        assert_eq!(batch.process_id, "p");
        assert_eq!(batch.lines[0].stream, LogStream::Stderr);
        assert_eq!(batch.lines[0].line, "boom");
    }

    #[test]
    fn single_line_decodes() {
        let message = decode(r#"{"kind":"line","processId":"p","id":9,"line":"hi","stream":"stdout"}"#);
        assert!(matches!(message, TailMessage::Line(LogLine { id: 9, .. })));
    }

    #[test]
    fn heartbeat_ignores_payload() {
        assert_eq!(decode(r#"{"kind":"heartbeat","at":12345}"#), TailMessage::Heartbeat);
    }

    #[test]
    fn unknown_kind_is_tolerated() {
        assert_eq!(decode(r#"{"kind":"future","x":1}"#), TailMessage::Unknown);
    }

    #[test]
    fn tail_request_is_camel_case() {
        let json = serde_json::to_string(&TailLogsRequest::one("p", 200)).expect("request encodes");
        assert_eq!(json, r#"{"processIds":["p"],"backlog":200}"#);
    }
}
