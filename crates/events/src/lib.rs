use std::sync::atomic::{AtomicU64, Ordering};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::broadcast;

const CAPACITY: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EventKind {
    #[serde(rename = "process.started")]
    Started,
    #[serde(rename = "process.exited")]
    Exited,
    #[serde(rename = "process.stopped")]
    Stopped,
    #[serde(rename = "process.failed")]
    Failed,
    #[serde(rename = "process.restarted")]
    Restarted,
    #[serde(rename = "process.healthy")]
    Healthy,
    #[serde(rename = "process.unhealthy")]
    Unhealthy,
    #[serde(rename = "process.crashed")]
    Crashed,
    #[serde(rename = "process.removed")]
    Removed,
    #[serde(rename = "process.auto_restarted")]
    AutoRestarted,
    #[serde(rename = "logs.alert")]
    LogsAlert,
}

impl EventKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Started => "process.started",
            Self::Exited => "process.exited",
            Self::Stopped => "process.stopped",
            Self::Failed => "process.failed",
            Self::Restarted => "process.restarted",
            Self::Healthy => "process.healthy",
            Self::Unhealthy => "process.unhealthy",
            Self::Crashed => "process.crashed",
            Self::Removed => "process.removed",
            Self::AutoRestarted => "process.auto_restarted",
            Self::LogsAlert => "logs.alert",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub id: u64,
    pub kind: EventKind,
    pub process_id: String,
    pub instance_id: Option<String>,
    pub timestamp: Timestamp,
    pub payload: Value,
}

pub struct Bus {
    sequence: AtomicU64,
    sender: broadcast::Sender<Event>,
}

impl Default for Bus {
    fn default() -> Self {
        Self::new()
    }
}

impl Bus {
    pub fn new() -> Self {
        Self { sequence: AtomicU64::new(0), sender: broadcast::Sender::new(CAPACITY) }
    }

    pub fn publish(&self, kind: EventKind, process_id: &str, instance_id: Option<&str>, payload: Value) -> Event {
        let event = Event {
            id: self.sequence.fetch_add(1, Ordering::SeqCst) + 1,
            kind,
            process_id: process_id.to_owned(),
            instance_id: instance_id.map(str::to_owned),
            timestamp: Timestamp::now(),
            payload,
        };
        let _ = self.sender.send(event.clone());
        event
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.sender.subscribe()
    }

    pub fn last_id(&self) -> u64 {
        self.sequence.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Arc;

    #[tokio::test]
    async fn subscribers_receive_published_events() {
        let bus = Bus::new();
        let mut rx = bus.subscribe();
        bus.publish(EventKind::Started, "p1", Some("run_1"), json!({"pid": 7}));
        let event = rx.recv().await.expect("event delivered");
        assert_eq!(event.kind, EventKind::Started);
        assert_eq!(event.process_id, "p1");
        assert_eq!(event.payload["pid"], 7);
    }

    #[test]
    fn publishing_without_subscribers_is_fine() {
        let bus = Bus::new();
        assert_eq!(bus.publish(EventKind::Exited, "p", None, Value::Null).id, 1);
    }

    #[tokio::test]
    async fn slow_subscriber_never_blocks_publisher_and_sees_lag() {
        let bus = Bus::new();
        let mut rx = bus.subscribe();
        for _ in 0..CAPACITY + 10 {
            bus.publish(EventKind::Started, "p", None, Value::Null);
        }
        assert!(matches!(rx.recv().await, Err(broadcast::error::RecvError::Lagged(10))));
    }

    #[test]
    fn ids_are_strictly_increasing_across_threads() {
        let bus = Arc::new(Bus::new());
        let mut rx = bus.subscribe();
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let bus = Arc::clone(&bus);
                std::thread::spawn(move || {
                    for _ in 0..100 {
                        bus.publish(EventKind::Healthy, "p", None, Value::Null);
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().expect("publisher thread");
        }
        assert_eq!(bus.last_id(), 800);
        let mut ids = Vec::new();
        while let Ok(event) = rx.try_recv() {
            ids.push(event.id);
        }
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 800);
    }

    #[test]
    fn kinds_serialize_to_wire_names() {
        assert_eq!(serde_json::to_string(&EventKind::Crashed).expect("encodes"), "\"process.crashed\"");
        assert_eq!(EventKind::Removed.as_str(), "process.removed");
    }
}
