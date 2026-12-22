use jiff::Timestamp;

use crate::{Entry, Query};

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("log sink: {0}")]
pub struct SinkError(pub String);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstanceRecord {
    pub process_id: String,
    pub instance_id: String,
    pub command: String,
    pub workdir: String,
    pub profile: String,
    pub started_at: Timestamp,
    pub pid: Option<u32>,
    pub exited_at: Option<Timestamp>,
    pub exit_code: Option<i32>,
}

pub trait Sink: Send + Sync {
    fn append(&self, process_id: &str, entry: &Entry);

    fn query(&self, process_id: &str, query: &Query) -> Result<Vec<Entry>, SinkError>;

    fn delete_process(&self, process_id: &str) -> Result<(), SinkError>;

    fn record_instance(&self, record: &InstanceRecord) -> Result<(), SinkError>;

    fn close(&self) -> Result<(), SinkError>;

    fn open_instances(&self) -> Result<Vec<InstanceRecord>, SinkError> {
        Ok(Vec::new())
    }

    fn dropped(&self) -> u64 {
        0
    }
}
