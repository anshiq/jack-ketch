use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use jk_events::{Bus, Event};
use jk_proto::api::{EventDto, EventStats, SubscribeEventsRequest};
use tokio::sync::broadcast::error::RecvError;
use tokio::task::JoinHandle;

use crate::error::{Error, Result, invalid};

pub const MAX_SUBS_PER_CLIENT: usize = 8;
pub const EVENT_RING_CAPACITY: usize = 256;
const HISTORY_CAPACITY: usize = 256;

struct Subscription {
    client: String,
    process: String,
    types: HashSet<String>,
    since: u64,
    buffer: Vec<EventDto>,
    dropped: u64,
}

impl Subscription {
    fn matches(&self, event: &Event) -> bool {
        (self.process.is_empty() || event.process_id == self.process)
            && (self.types.is_empty() || self.types.contains(event.kind.as_str()))
            && (self.since == 0 || event.id > self.since)
    }

    fn push(&mut self, event: &Event, total: &AtomicU64) {
        if self.buffer.len() == EVENT_RING_CAPACITY {
            self.dropped += 1;
            total.fetch_add(1, Ordering::Relaxed);
        } else {
            self.buffer.push(to_dto(event));
        }
    }
}

#[derive(Default)]
struct State {
    subscriptions: HashMap<String, Subscription>,
    by_client: HashMap<String, usize>,
    history: VecDeque<Event>,
    closed: bool,
}

struct Inner {
    state: Mutex<State>,
    dropped: AtomicU64,
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn distribute(&self, event: &Event) {
        let mut state = self.lock();
        state.history.push_back(event.clone());
        if state.history.len() > HISTORY_CAPACITY {
            state.history.pop_front();
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        for subscription in state.subscriptions.values_mut() {
            if subscription.matches(event) {
                subscription.push(event, &self.dropped);
            }
        }
    }
}

pub struct Subscriptions {
    inner: Arc<Inner>,
    pump: Mutex<Option<JoinHandle<()>>>,
}

pub fn to_dto(event: &Event) -> EventDto {
    EventDto {
        id: event.id.to_string(),
        kind: event.kind.as_str().to_owned(),
        process_id: event.process_id.clone(),
        instance_id: event.instance_id.clone().unwrap_or_default(),
        timestamp: event.timestamp.to_string(),
        payload: event.payload.clone(),
    }
}

fn new_id() -> String {
    let mut bytes = [0u8; 8];
    match getrandom::fill(&mut bytes) {
        Ok(()) => format!("sub_{}", hex::encode(bytes)),
        Err(_) => {
            static SEQUENCE: AtomicU64 = AtomicU64::new(0);
            format!("sub_{}", SEQUENCE.fetch_add(1, Ordering::Relaxed) + 1)
        }
    }
}

impl Subscriptions {
    pub fn new(bus: &Bus) -> Self {
        let inner = Arc::new(Inner { state: Mutex::new(State::default()), dropped: AtomicU64::new(0) });
        let weak: Weak<Inner> = Arc::downgrade(&inner);
        let mut receiver = bus.subscribe();
        let pump = tokio::spawn(async move {
            loop {
                let event = match receiver.recv().await {
                    Ok(event) => event,
                    Err(RecvError::Lagged(missed)) => {
                        let Some(inner) = weak.upgrade() else { return };
                        inner.dropped.fetch_add(missed, Ordering::Relaxed);
                        continue;
                    }
                    Err(RecvError::Closed) => return,
                };
                let Some(inner) = weak.upgrade() else { return };
                inner.distribute(&event);
            }
        });
        Self { inner, pump: Mutex::new(Some(pump)) }
    }

    pub fn subscribe(&self, client: &str, request: &SubscribeEventsRequest) -> Result<String> {
        if client.is_empty() {
            return Err(invalid("subscribe requires a client id"));
        }
        let since = match request.since.as_str() {
            "" | "last" => 0,
            other => other.parse().map_err(|_| invalid(format!("invalid since {other:?}: want an event id, \"last\" or empty")))?,
        };
        let mut state = self.inner.lock();
        if state.closed {
            return Err(invalid("subscription manager is closed"));
        }
        if state.by_client.get(client).copied().unwrap_or(0) >= MAX_SUBS_PER_CLIENT {
            return Err(invalid("subscription limit reached"));
        }
        let mut subscription = Subscription {
            client: client.to_owned(),
            process: request.process_id.clone(),
            types: request.types.iter().filter(|kind| !kind.is_empty()).cloned().collect(),
            since,
            buffer: Vec::new(),
            dropped: 0,
        };
        if since > 0 {
            for event in &state.history {
                if subscription.matches(event) {
                    subscription.push(event, &self.inner.dropped);
                }
            }
        }
        let id = new_id();
        state.subscriptions.insert(id.clone(), subscription);
        *state.by_client.entry(client.to_owned()).or_default() += 1;
        Ok(id)
    }

    pub fn get(&self, subscription_id: &str, limit: usize) -> Result<(Vec<EventDto>, u64)> {
        let mut state = self.inner.lock();
        let subscription = state.subscriptions.get_mut(subscription_id).ok_or_else(|| invalid("unknown subscription"))?;
        let dropped = std::mem::take(&mut subscription.dropped);
        if limit == 0 || limit >= subscription.buffer.len() {
            return Ok((std::mem::take(&mut subscription.buffer), dropped));
        }
        let rest = subscription.buffer.split_off(limit);
        Ok((std::mem::replace(&mut subscription.buffer, rest), dropped))
    }

    pub fn unsubscribe(&self, client: &str, subscription_id: &str) -> Result<()> {
        let mut state = self.inner.lock();
        let owner = state.subscriptions.get(subscription_id).map(|s| s.client.clone()).ok_or_else(|| invalid("unknown subscription"))?;
        if owner != client {
            return Err(Error::Invalid(format!("subscription {subscription_id:?} belongs to another client")));
        }
        state.subscriptions.remove(subscription_id);
        if let Some(count) = state.by_client.get_mut(client) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                state.by_client.remove(client);
            }
        }
        Ok(())
    }

    pub fn close_client(&self, client: &str) {
        let mut state = self.inner.lock();
        state.subscriptions.retain(|_, subscription| subscription.client != client);
        state.by_client.remove(client);
    }

    pub fn close(&self) {
        {
            let mut state = self.inner.lock();
            state.closed = true;
            state.subscriptions.clear();
            state.by_client.clear();
        }
        if let Some(pump) = self.pump.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take() {
            pump.abort();
        }
    }

    pub fn stats(&self) -> EventStats {
        EventStats { subscriptions: self.inner.lock().subscriptions.len(), dropped: self.inner.dropped.load(Ordering::Relaxed) }
    }
}

impl Drop for Subscriptions {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use jk_events::EventKind;
    use serde_json::json;

    use super::*;

    async fn settle() {
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    #[tokio::test]
    async fn filters_drains_and_replays() {
        let bus = Bus::new();
        let subs = Subscriptions::new(&bus);
        let all = subs.subscribe("c1", &SubscribeEventsRequest::default()).expect("all");
        let crashes = subs
            .subscribe(
                "c1",
                &SubscribeEventsRequest { process_id: "p2".into(), types: vec!["process.crashed".into()], since: String::new() },
            )
            .expect("filtered");
        let first = bus.publish(EventKind::Started, "p1", Some("i1"), json!({}));
        bus.publish(EventKind::Crashed, "p2", None, json!({"exit_code": 1}));
        settle().await;
        let (events, dropped) = subs.get(&all, 1).expect("get");
        assert_eq!((events.len(), dropped, events[0].kind.as_str(), events[0].instance_id.as_str()), (1, 0, "process.started", "i1"));
        assert_eq!(subs.get(&all, 0).expect("rest").0.len(), 1);
        assert!(subs.get(&all, 0).expect("empty").0.is_empty());
        assert_eq!(subs.get(&crashes, 0).expect("crashes").0[0].process_id, "p2");
        let replay = subs
            .subscribe("c2", &SubscribeEventsRequest { since: first.id.to_string(), ..SubscribeEventsRequest::default() })
            .expect("replay");
        assert_eq!(subs.get(&replay, 0).expect("replayed").0[0].kind, "process.crashed");
        assert!(subs.unsubscribe("c2", &all).is_err());
        subs.unsubscribe("c1", &all).expect("unsubscribe");
        assert!(subs.get(&all, 0).is_err());
        assert_eq!(subs.stats().subscriptions, 2);
        subs.close_client("c1");
        assert_eq!(subs.stats().subscriptions, 1);
    }

    #[tokio::test]
    async fn limits_and_overflow() {
        let bus = Bus::new();
        let subs = Subscriptions::new(&bus);
        for _ in 0..MAX_SUBS_PER_CLIENT {
            subs.subscribe("c", &SubscribeEventsRequest::default()).expect("subscribe");
        }
        assert!(subs.subscribe("c", &SubscribeEventsRequest::default()).is_err());
        assert!(subs.subscribe("", &SubscribeEventsRequest::default()).is_err());
        assert!(subs.subscribe("d", &SubscribeEventsRequest { since: "x".into(), ..SubscribeEventsRequest::default() }).is_err());
        let one = subs.subscribe("d", &SubscribeEventsRequest::default()).expect("one");
        for _ in 0..EVENT_RING_CAPACITY + 5 {
            bus.publish(EventKind::Healthy, "p", None, json!({}));
        }
        settle().await;
        let (events, dropped) = subs.get(&one, 0).expect("get");
        assert_eq!((events.len(), dropped), (EVENT_RING_CAPACITY, 5));
    }
}
