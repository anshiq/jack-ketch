use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub const SESSION_LEASE_GRACE: Duration = Duration::from_secs(30);

const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SessionKind {
    Mcp,
    Cli,
    Web,
    Desktop,
}

impl SessionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mcp => "mcp",
            Self::Cli => "cli",
            Self::Web => "web",
            Self::Desktop => "gui",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "mcp" => Self::Mcp,
            "cli" => Self::Cli,
            "web" => Self::Web,
            "gui" | "desktop" => Self::Desktop,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
    pub id: String,
    pub kind: SessionKind,
    pub harness: String,
    pub harness_version: String,
    pub client_name: String,
    pub client_pid: Option<u32>,
    pub workspace_id: String,
    pub started_at: jiff::Timestamp,
    pub last_seen: Instant,
    pub last_seen_at: jiff::Timestamp,
    pub closed: Option<Instant>,
    pub closed_at: Option<jiff::Timestamp>,
}

#[derive(Default)]
struct State {
    sessions: HashMap<String, Session>,
    by_workspace: HashMap<String, HashSet<String>>,
}

#[derive(Default)]
pub struct Sessions {
    state: Mutex<State>,
}

pub fn session_id() -> String {
    let mut random = [0u8; 10];
    let _ = getrandom::fill(&mut random);
    let millis = u64::try_from(jiff::Timestamp::now().as_millisecond()).unwrap_or(0) & 0xffff_ffff_ffff;
    let mut out = [0u8; 16];
    let mut value = millis;
    for slot in out[..12].iter_mut().rev() {
        *slot = ALPHABET[(value & 31) as usize];
        value >>= 5;
    }
    let (mut accumulator, mut bits, mut index) = (0u32, 0u32, 12);
    for byte in random {
        if index >= 16 {
            break;
        }
        accumulator = (accumulator << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 && index < 16 {
            bits -= 5;
            out[index] = ALPHABET[((accumulator >> bits) & 31) as usize];
            index += 1;
        }
        accumulator &= (1 << bits) - 1;
    }
    format!("sess_{}", String::from_utf8_lossy(&out[..index]))
}

impl Sessions {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn register(&self, kind: SessionKind, harness: &str, client_pid: Option<u32>, workspace_id: &str) -> Session {
        let now = Instant::now();
        let session = Session {
            id: session_id(),
            kind,
            harness: if harness.is_empty() { "unknown".into() } else { harness.to_owned() },
            harness_version: String::new(),
            client_name: String::new(),
            client_pid,
            workspace_id: workspace_id.to_owned(),
            started_at: jiff::Timestamp::now(),
            last_seen: now,
            last_seen_at: jiff::Timestamp::now(),
            closed: None,
            closed_at: None,
        };
        self.insert(session.clone());
        session
    }

    pub fn insert(&self, session: Session) {
        let mut state = self.lock();
        if !session.workspace_id.is_empty() {
            state.by_workspace.entry(session.workspace_id.clone()).or_default().insert(session.id.clone());
        }
        state.sessions.insert(session.id.clone(), session);
    }

    pub fn get(&self, id: &str) -> Option<Session> {
        self.lock().sessions.get(id).cloned()
    }

    pub fn close(&self, id: &str) -> Result<(), String> {
        let mut state = self.lock();
        let session = state.sessions.get_mut(id).ok_or_else(|| format!("session {id} not found"))?;
        if session.closed.is_some() {
            return Ok(());
        }
        session.closed = Some(Instant::now());
        session.closed_at = Some(jiff::Timestamp::now());
        let workspace = session.workspace_id.clone();
        if let Some(set) = state.by_workspace.get_mut(&workspace) {
            set.remove(id);
        }
        Ok(())
    }

    pub fn heartbeat(&self, id: &str) -> Result<(), String> {
        let mut state = self.lock();
        let session = state.sessions.get_mut(id).ok_or_else(|| format!("session {id} not found"))?;
        if session.closed.is_some() {
            return Err(format!("session {id} is closed"));
        }
        session.last_seen = Instant::now();
        session.last_seen_at = jiff::Timestamp::now();
        Ok(())
    }

    pub fn update(&self, id: &str, change: impl FnOnce(&mut Session)) -> Result<(), String> {
        let mut state = self.lock();
        let session = state.sessions.get_mut(id).ok_or_else(|| format!("session {id} not found"))?;
        change(session);
        Ok(())
    }

    pub fn set_workspace(&self, id: &str, workspace_id: &str) -> Result<(), String> {
        let mut state = self.lock();
        let session = state.sessions.get_mut(id).ok_or_else(|| format!("session {id} not found"))?;
        let previous = std::mem::replace(&mut session.workspace_id, workspace_id.to_owned());
        let open = session.closed.is_none();
        if let Some(set) = state.by_workspace.get_mut(&previous) {
            set.remove(id);
        }
        if !workspace_id.is_empty() && open {
            state.by_workspace.entry(workspace_id.to_owned()).or_default().insert(id.to_owned());
        }
        Ok(())
    }

    pub fn forget(&self, older_than: Duration) -> usize {
        let mut state = self.lock();
        let before = state.sessions.len();
        state.sessions.retain(|_, session| session.closed.is_none_or(|closed| closed.elapsed() < older_than));
        before - state.sessions.len()
    }

    pub fn list(&self) -> Vec<Session> {
        self.lock().sessions.values().filter(|s| s.closed.is_none()).cloned().collect()
    }

    pub fn by_workspace(&self, workspace_id: &str) -> Vec<Session> {
        let state = self.lock();
        state
            .by_workspace
            .get(workspace_id)
            .map(|ids| ids.iter().filter_map(|id| state.sessions.get(id)).filter(|s| s.closed.is_none()).cloned().collect())
            .unwrap_or_default()
    }

    pub fn count(&self) -> usize {
        self.lock().sessions.values().filter(|s| s.closed.is_none()).count()
    }

    pub fn reap_expired(&self, max_idle: Duration) -> Vec<String> {
        if max_idle.is_zero() {
            return Vec::new();
        }
        let mut state = self.lock();
        let now = Instant::now();
        let expired: Vec<(String, String)> = state
            .sessions
            .values()
            .filter(|s| s.closed.is_none() && now.duration_since(s.last_seen) > max_idle)
            .map(|s| (s.id.clone(), s.workspace_id.clone()))
            .collect();
        for (id, workspace) in &expired {
            if let Some(session) = state.sessions.get_mut(id) {
                session.closed = Some(now);
                session.closed_at = Some(jiff::Timestamp::now());
            }
            if let Some(set) = state.by_workspace.get_mut(workspace) {
                set.remove(id);
            }
        }
        expired.into_iter().map(|(id, _)| id).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifecycle_matches_go() {
        let sessions = Sessions::default();
        let a = sessions.register(SessionKind::Mcp, "", Some(42), "ws1");
        assert!(a.id.starts_with("sess_") && a.id.len() == 21, "{}", a.id);
        assert_eq!(a.harness, "unknown");
        sessions.register(SessionKind::Web, "browser", None, "ws1");
        assert_eq!(sessions.by_workspace("ws1").len(), 2);
        sessions.set_workspace(&a.id, "ws2").expect("move");
        assert_eq!((sessions.by_workspace("ws1").len(), sessions.by_workspace("ws2").len()), (1, 1));
        sessions.close(&a.id).expect("close");
        assert!(sessions.heartbeat(&a.id).is_err());
        assert_eq!(sessions.count(), 1);
        assert_eq!(sessions.forget(Duration::ZERO), 1);
        assert!(sessions.get(&a.id).is_none());
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(sessions.reap_expired(Duration::from_millis(1)).len(), 1);
        assert_eq!(sessions.count(), 0);
    }
}
