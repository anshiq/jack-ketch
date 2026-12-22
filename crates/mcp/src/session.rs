use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use rmcp::model::{ElicitRequestParams, ProgressNotificationParam, ProgressToken, ProtocolVersion};
use rmcp::service::{Peer, RoleServer};
use serde_json::{Map, Value, json};
use tokio::task::JoinHandle;

pub enum Approval {
    Unsupported,
    Pending(Value),
    Answered { accepted: bool, action: String, content: Value },
}

pub struct Call {
    pub args: Map<String, Value>,
    pub inputs: BTreeMap<String, Value>,
    pub peer: Option<Peer<RoleServer>>,
    pub progress_token: Option<ProgressToken>,
    pub progress_every: Duration,
}

pub struct Progress(Option<JoinHandle<()>>);

impl Progress {
    pub fn stop(mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
        }
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
        }
    }
}

impl Call {
    pub fn plain(args: Map<String, Value>) -> Self {
        Self { args, inputs: BTreeMap::new(), peer: None, progress_token: None, progress_every: Duration::from_secs(5) }
    }

    fn modern(&self) -> bool {
        self.peer
            .as_ref()
            .and_then(Peer::peer_info)
            .is_some_and(|info| info.protocol_version.as_str() >= ProtocolVersion::V_2026_07_28.as_str())
    }

    fn can_elicit(&self) -> bool {
        self.peer.as_ref().and_then(Peer::peer_info).is_some_and(|info| info.capabilities.elicitation.is_some())
    }

    pub async fn approve(&self, key: &str, message: String, schema: Value) -> Approval {
        if !self.can_elicit() {
            return Approval::Unsupported;
        }
        if let Some(answer) = self.inputs.get(key) {
            return answered(answer);
        }
        let params = json!({"mode": "form", "message": message, "requestedSchema": schema});
        if self.modern() {
            return Approval::Pending(json!({key: {"method": "elicitation/create", "params": params}}));
        }
        let (Some(peer), Ok(params)) = (&self.peer, serde_json::from_value::<ElicitRequestParams>(params)) else {
            return Approval::Unsupported;
        };
        match peer.create_elicitation(params).await {
            Ok(result) => answered(&serde_json::to_value(result).unwrap_or_default()),
            Err(err) => {
                tracing::warn!(%err, "elicitation failed");
                Approval::Unsupported
            }
        }
    }

    pub async fn root(&self) -> Option<String> {
        let peer = self.peer.as_ref()?;
        let info = peer.peer_info()?;
        if info.capabilities.roots.is_none() || self.modern() {
            return None;
        }
        #[allow(deprecated)]
        let roots = tokio::time::timeout(Duration::from_secs(3), peer.list_roots()).await.ok()?.ok()?;
        let roots = serde_json::to_value(roots).ok()?;
        roots["roots"].as_array()?.iter().find_map(|root| {
            let path = percent_decode(root["uri"].as_str()?.strip_prefix("file://")?);
            std::path::Path::new(&path).is_dir().then_some(path)
        })
    }

    pub fn progress(&self, budget: Duration, label: String) -> Progress {
        let (Some(peer), Some(token)) = (self.peer.clone(), self.progress_token.clone()) else { return Progress(None) };
        let every = self.progress_every;
        let started = Instant::now();
        Progress(Some(tokio::spawn(async move {
            let mut ticker = tokio::time::interval(every);
            ticker.tick().await;
            loop {
                ticker.tick().await;
                let elapsed = started.elapsed();
                let message = format!("{label} ({}s of {}s)", elapsed.as_secs(), budget.as_secs());
                let param = ProgressNotificationParam::new(token.clone(), elapsed.as_secs_f64())
                    .with_total(budget.as_secs_f64())
                    .with_message(message);
                if peer.notify_progress(param).await.is_err() {
                    return;
                }
            }
        })))
    }
}

fn answered(value: &Value) -> Approval {
    let action = value["action"].as_str().unwrap_or("cancel").to_owned();
    Approval::Answered { accepted: action == "accept", action, content: value.get("content").cloned().unwrap_or(Value::Null) }
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && let Some(hex) = text.get(index + 1..index + 3)
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
