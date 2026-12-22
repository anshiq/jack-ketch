use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use jiff::{SignedDuration, Timestamp};
use jk_logs::ProcessLogs;

use crate::backoff::Backoff;
use crate::cgroup::Usage;
use crate::instance::Instance;
use crate::spec::{CompiledSupervision, RestartPolicy, StartSpec};
use crate::tape::OutputTape;
use crate::{BackoffInfo, Error, HealthSnapshot, HealthState, Info, Status};

pub(crate) struct State {
    pub spec: Arc<StartSpec>,
    pub supervision: Arc<CompiledSupervision>,
    pub grace: Duration,
    pub instance: Option<Arc<Instance>>,
    pub restarts: u32,
    pub backoff: Backoff,
    pub crashed: bool,
    pub removed: bool,
}

pub struct ManagedProcess {
    id: String,
    logs: Arc<ProcessLogs>,
    state: Mutex<State>,
    pub(crate) op_lock: tokio::sync::Mutex<()>,
    ready: AtomicBool,
    health: Mutex<HealthSnapshot>,
}

impl ManagedProcess {
    pub(crate) fn new(id: String, logs: Arc<ProcessLogs>, spec: StartSpec, grace: Duration) -> Self {
        let supervision = Arc::new(CompiledSupervision::compile(&spec.supervision));
        let state = State {
            spec: Arc::new(spec),
            supervision,
            grace,
            instance: None,
            restarts: 0,
            backoff: Backoff::default(),
            crashed: false,
            removed: false,
        };
        Self {
            id,
            logs,
            state: Mutex::new(state),
            op_lock: tokio::sync::Mutex::new(()),
            ready: AtomicBool::new(false),
            health: Mutex::new(HealthSnapshot::default()),
        }
    }

    pub(crate) fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn health_lock(&self) -> MutexGuard<'_, HealthSnapshot> {
        self.health.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn logs(&self) -> &Arc<ProcessLogs> {
        &self.logs
    }

    pub fn spec(&self) -> Arc<StartSpec> {
        Arc::clone(&self.state().spec)
    }

    pub(crate) fn supervision(&self) -> Arc<CompiledSupervision> {
        Arc::clone(&self.state().supervision)
    }

    pub(crate) fn instance(&self) -> Option<Arc<Instance>> {
        self.state().instance.clone()
    }

    pub fn instance_id(&self) -> Option<String> {
        self.state().instance.as_ref().map(|instance| instance.id.clone())
    }

    pub fn entry_from(&self) -> u64 {
        self.state().instance.as_ref().map_or(0, |instance| instance.entry_from)
    }

    pub fn info(&self) -> Info {
        let state = self.state();
        let spec = &state.spec;
        let base = Info {
            id: self.id.clone(),
            instance_id: None,
            status: Status::Created,
            command: spec.command.clone(),
            args: spec.args.clone(),
            workdir: spec.workdir.clone(),
            pid: None,
            started_at: None,
            exited_at: None,
            exit_code: None,
            exit_signal: None,
            profile: spec.profile.clone(),
            restarts: state.restarts,
            terminal: false,
        };
        let Some(instance) = &state.instance else { return base };
        let snapshot = instance.snapshot();
        Info {
            instance_id: Some(instance.id.clone()),
            status: if state.crashed { Status::Crashed } else { snapshot.status },
            pid: snapshot.pid,
            started_at: snapshot.started_at,
            exited_at: snapshot.exited_at,
            exit_code: snapshot.exit_code,
            exit_signal: snapshot.exit_signal,
            terminal: instance.has_terminal(),
            ..base
        }
    }

    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::SeqCst)
    }

    pub(crate) fn set_ready(&self, ready: bool) {
        self.ready.store(ready, Ordering::SeqCst);
    }

    pub fn health(&self) -> HealthSnapshot {
        self.health_lock().clone()
    }

    pub(crate) fn reset_health(&self) {
        self.set_ready(false);
        *self.health_lock() = HealthSnapshot::default();
    }

    pub(crate) fn record_health(&self, ok: bool, latency: Duration) -> u32 {
        let mut health = self.health_lock();
        let failures = if ok { 0 } else { health.consecutive_failures + 1 };
        let state = if ok { HealthState::Healthy } else { health.state };
        *health = HealthSnapshot { state, consecutive_failures: failures, last_latency: Some(latency), last_probe: Some(Timestamp::now()) };
        failures
    }

    pub(crate) fn mark_unhealthy(&self, failures: u32) {
        let mut health = self.health_lock();
        health.state = HealthState::Unhealthy;
        health.consecutive_failures = failures;
    }

    pub fn restart_policy(&self) -> RestartPolicy {
        self.state().supervision.spec.restart.policy
    }

    pub fn backoff_info(&self) -> BackoffInfo {
        let state = self.state();
        let window_started_at = state.backoff.window_start.and_then(|start| {
            let elapsed = SignedDuration::try_from(Instant::now().duration_since(start)).ok()?;
            Timestamp::now().checked_sub(elapsed).ok()
        });
        BackoffInfo { restarts: state.backoff.restarts, window_started_at }
    }

    pub fn send_stdin(&self, data: &[u8]) -> Result<(), Error> {
        let instance = self.instance().ok_or_else(|| Error::NotRunning(self.id.clone()))?;
        if instance.snapshot().status.is_finished() {
            return Err(Error::NotRunning(self.id.clone()));
        }
        instance.send_stdin(data)
    }

    pub fn close_stdin(&self) {
        if let Some(instance) = self.instance() {
            instance.close_stdin();
        }
    }

    pub fn terminal(&self) -> Option<Arc<OutputTape>> {
        self.instance().and_then(|instance| instance.tape.clone())
    }

    pub fn resize(&self, rows: u16, cols: u16) -> Result<(), Error> {
        let instance = self.instance().ok_or_else(|| Error::NotRunning(self.id.clone()))?;
        instance.resize(rows, cols).map_err(|_| Error::NoTerminal(self.id.clone()))
    }

    pub fn usage(&self) -> Option<Usage> {
        self.instance().and_then(|instance| instance.usage())
    }

    pub fn ports(&self) -> Vec<u16> {
        match self.info() {
            Info { status, pid: Some(pid), .. } if status.is_active() => crate::procfs::listening_ports(pid),
            _ => Vec::new(),
        }
    }

    pub async fn wait_exit(&self) -> Info {
        if let Some(instance) = self.instance() {
            instance.wait_done().await;
        }
        self.info()
    }
}
