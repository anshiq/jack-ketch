use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachRequest {
    pub process_id: String,
    pub backlog: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AttachChunk {
    pub id: u64,
    pub data: String,
    pub line: String,
}

impl AttachChunk {
    pub fn text(&self) -> &str {
        if self.data.is_empty() { &self.line } else { &self.data }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AttachBatch {
    pub lines: Vec<AttachChunk>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum AttachMessage {
    Batch(AttachBatch),
    Output(AttachChunk),
    Line(AttachChunk),
    Heartbeat,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendStdinRequest {
    pub process_id: String,
    pub data: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenShellRequest {
    pub process_id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OpenShellResponse {
    pub process_id: String,
    pub command: String,
    pub workdir: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_and_output_decode() {
        let batch: AttachMessage =
            serde_json::from_str(r#"{"kind":"batch","lines":[{"id":1,"line":"a"},{"id":2,"data":"b"}]}"#).expect("batch");
        let AttachMessage::Batch(batch) = batch else { panic!("expected batch") };
        assert_eq!(batch.lines.iter().map(AttachChunk::text).collect::<Vec<_>>(), vec!["a", "b"]);
        let output: AttachMessage = serde_json::from_str(r#"{"kind":"output","id":3,"data":"c"}"#).expect("output");
        assert!(matches!(output, AttachMessage::Output(AttachChunk { id: 3, .. })));
    }

    #[test]
    fn requests_are_camel_case() {
        let json = serde_json::to_string(&SendStdinRequest { process_id: "p".into(), data: "ls\r".into() }).expect("encodes");
        assert_eq!(json, r#"{"processId":"p","data":"ls\r"}"#);
    }
}
