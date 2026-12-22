use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use futures::future::{BoxFuture, join_all};
use jiff::Timestamp;
use jk_events::{Bus, EventKind};
use jk_logs::{InstanceRecord, LogStore, Sink};
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::backoff::Backoff;
use crate::cgroup::Cgroup;
use crate::instance::Instance;
use crate::process::ManagedProcess;
use crate::signal::{Signal, pid_alive, signal_group};
use crate::spawn::{ExitOutcome, Launch, Spawned, spawn_pipes, spawn_pty};
use crate::spec::{CompiledSupervision, Io, RestartPolicy, StartSpec};
use crate::tape::{DEFAULT_TAPE_BYTES, OutputTape};
use crate::{Error, Info, Snapshot, Status, health};

const KILL_WAIT: Duration = Duration::from_secs(2);
const READER_DRAIN: Duration = Duration::from_secs(2);
const ADOPTED_POLL: Duration = Duration::from_millis(500);

#[derive(Clone)]
pub struct Options {
    pub log_capacity: usize,
    pub default_grace: Duration,
    pub max_exited: Option<usize>,
    pub exited_ttl: Duration,
    pub tape_bytes: usize,
    pub sink: Option<Arc<dyn Sink>>,
    pub events: Option<Arc<Bus>>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            log_capacity: 10_000,
            default_grace: Duration::from_secs(5),
            max_exited: None,
            exited_ttl: Duration::from_secs(300),
            tape_bytes: DEFAULT_TAPE_BYTES,
            sink: None,
            events: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdoptRecord {
    pub process_id: String,
    pub instance_id: String,
    pub command: String,
    pub workdir: std::path::PathBuf,
    pub profile: String,
    pub started_at: Timestamp,
    pub pid: u32,
}

struct Inner {
    options: Options,
    logs: LogStore,
    events: Arc<Bus>,
    processes: Mutex<HashMap<String, Arc<ManagedProcess>>>,
    exited_ttl_ms: AtomicU64,
    closing: watch::Sender<bool>,
}

#[derive(Clone)]
pub struct Manager {
    inner: Arc<Inner>,
}

impl Manager {
    pub fn new(options: Options) -> Self {
        let events = options.events.clone().unwrap_or_default();
        let logs = LogStore::new(options.log_capacity, options.sink.clone());
        let ttl = u64::try_from(options.exited_ttl.as_millis()).unwrap_or(u64::MAX);
        let inner = Inner {
            options,
            logs,
            events,
            processes: Mutex::new(HashMap::new()),
            exited_ttl_ms: AtomicU64::new(ttl),
            closing: watch::Sender::new(false),
        };
        Self { inner: Arc::new(inner) }
    }

    fn from_weak(weak: &Weak<Inner>) -> Option<Self> {
        weak.upgrade().map(|inner| Self { inner })
    }

    fn weak(&self) -> Weak<Inner> {
        Arc::downgrade(&self.inner)
    }

    fn table(&self) -> MutexGuard<'_, HashMap<String, Arc<ManagedProcess>>> {
        self.inner.processes.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn events(&self) -> &Arc<Bus> {
        &self.inner.events
    }

    pub fn logs(&self) -> &LogStore {
        &self.inner.logs
    }

    pub fn get(&self, id: &str) -> Option<Arc<ManagedProcess>> {
        self.table().get(id).cloned()
    }

    pub fn list(&self) -> Vec<Arc<ManagedProcess>> {
        let mut processes: Vec<_> = self.table().values().cloned().collect();
        processes.sort_by(|a, b| a.id().cmp(b.id()));
        processes
    }

    fn require(&self, id: &str) -> Result<Arc<ManagedProcess>, Error> {
        self.get(id).ok_or_else(|| Error::NotFound(id.to_owned()))
    }

    pub fn exited_ttl(&self) -> Duration {
        Duration::from_millis(self.inner.exited_ttl_ms.load(Ordering::SeqCst))
    }

    pub fn set_exited_ttl(&self, ttl: Duration) {
        if !ttl.is_zero() {
            self.inner.exited_ttl_ms.store(u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX), Ordering::SeqCst);
        }
    }

    pub async fn start(&self, spec: StartSpec) -> Result<Arc<ManagedProcess>, Error> {
        spec.validate()?;
        let id = new_id("proc_");
        let grace = spec.grace.filter(|grace| !grace.is_zero()).unwrap_or(self.inner.options.default_grace);
        let logs = self.inner.logs.get_or_create(&id);
        let process = Arc::new(ManagedProcess::new(id.clone(), logs, spec, grace));
        self.table().insert(id.clone(), Arc::clone(&process));
        let started = {
            let _guard = process.op_lock.lock().await;
            self.start_instance(&process)
        };
        if let Err(err) = started {
            self.table().remove(&id);
            self.inner.logs.delete(&id);
            return Err(err);
        }
        self.spawn_housekeeping();
        Ok(process)
    }

    pub async fn stop(&self, id: &str) -> Result<(), Error> {
        let process = self.require(id)?;
        let _guard = process.op_lock.lock().await;
        self.stop_instance(&process).await;
        Ok(())
    }

    pub fn signal(&self, id: &str, signal: Signal) -> Result<(), Error> {
        let process = self.require(id)?;
        let info = process.info();
        match info.pid {
            Some(pid) if matches!(info.status, Status::Starting | Status::Running | Status::Stopping | Status::Crashed) => {
                deliver(process.instance().as_deref(), pid, signal)
            }
            _ => Err(Error::NotRunning(id.to_owned())),
        }
    }

    pub async fn restart(&self, id: &str) -> Result<(), Error> {
        self.restart_with(id, None).await
    }

    pub async fn restart_with(&self, id: &str, spec: Option<StartSpec>) -> Result<(), Error> {
        if let Some(spec) = &spec {
            spec.validate()?;
        }
        let process = self.require(id)?;
        let _guard = process.op_lock.lock().await;
        if matches!(process.info().status, Status::Running | Status::Starting) {
            self.stop_instance(&process).await;
        }
        {
            let mut state = process.state();
            state.restarts += 1;
            state.backoff = Backoff::default();
            state.crashed = false;
            if let Some(spec) = spec {
                if let Some(grace) = spec.grace.filter(|grace| !grace.is_zero()) {
                    state.grace = grace;
                }
                state.supervision = Arc::new(CompiledSupervision::compile(&spec.supervision));
                state.spec = Arc::new(spec);
            }
        }
        self.start_instance(&process)
    }

    pub fn set_restart_policy(&self, id: &str, policy: RestartPolicy) -> Result<(), Error> {
        let process = self.require(id)?;
        let mut state = process.state();
        let mut supervision = state.supervision.spec.clone();
        supervision.restart.policy = policy;
        state.supervision = Arc::new(CompiledSupervision::compile(&supervision));
        Ok(())
    }

    pub async fn remove(&self, id: &str, force: bool) -> Result<(), Error> {
        let process = self.require(id)?;
        let _guard = process.op_lock.lock().await;
        let status = process.info().status;
        if status.is_active() {
            if !force {
                return Err(Error::Busy { id: id.to_owned(), status: status.to_string() });
            }
            self.stop_instance(&process).await;
        }
        self.table().remove(id);
        process.state().removed = true;
        self.inner.logs.delete(id);
        self.inner.events.publish(EventKind::Removed, id, None, Value::Null);
        Ok(())
    }

    pub async fn shutdown(&self, timeout: Duration) -> Result<(), Error> {
        let stops = self.list().into_iter().map(|process| {
            let manager = self.clone();
            async move {
                let _guard = process.op_lock.lock().await;
                manager.stop_instance(&process).await;
            }
        });
        let finished = tokio::time::timeout(timeout, join_all(stops)).await;
        self.inner.closing.send_replace(true);
        if finished.is_err() {
            for process in self.list() {
                if let Some(instance) = process.instance()
                    && !instance.is_done()
                    && let Some(pid) = instance.pid()
                {
                    let _ = deliver(Some(&instance), pid, Signal::Kill);
                }
            }
        }
        finished.map(drop).map_err(|_| Error::Timeout(timeout))
    }

    pub fn adopt(&self, records: Vec<AdoptRecord>) -> (usize, usize) {
        let mut adopted = 0;
        let mut skipped = 0;
        for record in records {
            let workdir_ok = record.workdir.as_os_str().is_empty() || record.workdir.is_dir();
            if record.pid == 0 || !pid_alive(record.pid) || self.get(&record.process_id).is_some() || !workdir_ok {
                if !workdir_ok {
                    tracing::warn!(process_id = %record.process_id, pid = record.pid, "adopt: workdir missing; skipping");
                }
                skipped += 1;
                continue;
            }
            let spec = StartSpec {
                command: record.command.clone(),
                workdir: record.workdir.clone(),
                profile: record.profile.clone(),
                ..StartSpec::default()
            };
            let grace = self.inner.options.default_grace;
            let logs = self.inner.logs.get_or_create(&record.process_id);
            let process = Arc::new(ManagedProcess::new(record.process_id.clone(), logs, spec, grace));
            let snapshot =
                Snapshot { status: Status::Running, pid: Some(record.pid), started_at: Some(record.started_at), ..Snapshot::default() };
            let instance = Arc::new(Instance::adopted(record.instance_id.clone(), snapshot, grace));
            process.state().instance = Some(Arc::clone(&instance));
            self.table().insert(record.process_id.clone(), Arc::clone(&process));
            tracing::warn!(process_id = %record.process_id, pid = record.pid, command = %record.command, "adopted orphaned process");
            let weak = self.weak();
            tokio::spawn(watch_adopted(weak, process, instance));
            adopted += 1;
        }
        (adopted, skipped)
    }

    fn start_instance(&self, process: &Arc<ManagedProcess>) -> Result<(), Error> {
        let (spec, grace) = {
            let state = process.state();
            (Arc::clone(&state.spec), state.grace)
        };
        let instance_id = new_id("run_");
        let tape = match spec.io {
            Io::Pty { .. } => Some(Arc::new(OutputTape::new(self.inner.options.tape_bytes))),
            Io::Pipes => None,
        };
        let cgroup =
            (spec.limits.is_enabled() || crate::cgroup::ALWAYS).then(|| Cgroup::create(process.id(), &spec.limits)).and_then(|created| {
                match created {
                    Ok(cgroup) => Some(cgroup),
                    Err(reason) => {
                        tracing::warn!(process_id = %process.id(), %reason, "resource limits unavailable; running unlimited");
                        None
                    }
                }
            });
        let (program, args) = match &cgroup {
            Some(cgroup) => cgroup.wrap(&spec.command, &spec.args),
            None => (spec.command.clone(), spec.args.clone()),
        };
        let instance = Arc::new(Instance::new(instance_id.clone(), process.logs().next_id(), grace, tape.clone(), cgroup));
        process.reset_health();
        process.state().instance = Some(Arc::clone(&instance));
        let launch =
            Launch { program: &program, args: &args, workdir: &spec.workdir, env: spec.env.as_deref(), logs: Arc::clone(process.logs()) };
        let spawned = match (spec.io, tape) {
            (Io::Pty { rows, cols }, Some(tape)) => spawn_pty(launch, tape, rows, cols),
            _ => spawn_pipes(launch),
        };
        match spawned {
            Ok(spawned) => {
                self.launched(process, &instance, spawned);
                Ok(())
            }
            Err(reason) => {
                instance.update(|snapshot| {
                    snapshot.status = Status::Failed;
                    snapshot.exited_at = Some(Timestamp::now());
                    snapshot.exit_code = Some(-1);
                });
                instance.release_cgroup();
                instance.finish();
                self.inner.events.publish(EventKind::Failed, process.id(), Some(&instance_id), json!({ "error": reason }));
                Err(Error::Spawn { command: spec.command.clone(), reason })
            }
        }
    }

    fn launched(&self, process: &Arc<ManagedProcess>, instance: &Arc<Instance>, spawned: Spawned) {
        let started_at = Timestamp::now();
        instance.update(|snapshot| {
            snapshot.status = Status::Running;
            snapshot.pid = Some(spawned.pid);
            snapshot.started_at = Some(started_at);
        });
        if let Some(cgroup) = &instance.cgroup {
            cgroup.attach(spawned.pid, spawned.handle);
        }
        instance.attach(spawned.stdin, spawned.master);
        self.record(process, instance);
        let weak = self.weak();
        tokio::spawn(watch_exit(weak.clone(), Arc::clone(process), Arc::clone(instance), spawned.exit, spawned.readers));
        tokio::spawn(supervise_health(weak, Arc::clone(process), Arc::clone(instance)));
        self.inner.events.publish(EventKind::Started, process.id(), Some(&instance.id), json!({ "pid": spawned.pid }));
    }

    async fn stop_instance(&self, process: &ManagedProcess) {
        if !process.info().status.is_active() {
            return;
        }
        let Some(instance) = process.instance() else { return };
        instance.update(|snapshot| snapshot.status = Status::Stopping);
        instance.request_stop();
        instance.close_stdin();
        let Some(pid) = instance.pid() else {
            instance.finish();
            return;
        };
        if instance.has_terminal() {
            let _ = deliver(Some(&instance), pid, Signal::Hup);
        }
        let _ = deliver(Some(&instance), pid, Signal::Term);
        if tokio::time::timeout(instance.grace, instance.wait_done()).await.is_ok() {
            return;
        }
        let _ = deliver(Some(&instance), pid, Signal::Kill);
        if tokio::time::timeout(KILL_WAIT, instance.wait_done()).await.is_err() {
            instance.finish();
        }
    }

    fn record(&self, process: &ManagedProcess, instance: &Instance) {
        let Some(sink) = self.inner.logs.sink() else { return };
        let spec = process.spec();
        let snapshot = instance.snapshot();
        let record = InstanceRecord {
            process_id: process.id().to_owned(),
            instance_id: instance.id.clone(),
            command: spec.command.clone(),
            workdir: spec.workdir.display().to_string(),
            profile: spec.profile.clone(),
            started_at: snapshot.started_at.unwrap_or_else(Timestamp::now),
            pid: snapshot.pid,
            exited_at: snapshot.exited_at,
            exit_code: snapshot.exit_code,
        };
        if let Err(err) = sink.record_instance(&record) {
            tracing::warn!(process_id = %process.id(), %err, "could not record instance");
        }
    }

    fn after_exit(&self, process: &Arc<ManagedProcess>, instance: &Arc<Instance>, outcome: &ExitOutcome) {
        let kind = if instance.stop_requested() { EventKind::Stopped } else { EventKind::Exited };
        self.inner.events.publish(kind, process.id(), Some(&instance.id), json!({ "exit_code": outcome.code, "signal": outcome.signal }));
        self.schedule_expiry(process.id().to_owned(), instance.id.clone());
        self.spawn_housekeeping();
        self.maybe_schedule_restart(process, instance, outcome.code);
    }

    fn maybe_schedule_restart(&self, process: &Arc<ManagedProcess>, instance: &Instance, code: i32) {
        if instance.stop_requested() {
            return;
        }
        match process.restart_policy() {
            RestartPolicy::Never => return,
            RestartPolicy::OnFailure if code == 0 => return,
            RestartPolicy::OnFailure | RestartPolicy::Always => {}
        }
        let delay = {
            let mut state = process.state();
            let spec = state.supervision.spec.restart.clone();
            state.backoff.next_delay(Instant::now(), &spec)
        };
        match delay {
            Some(delay) => self.schedule_restart(Arc::clone(process), instance.id.clone(), delay),
            None => self.mark_crashed(process, instance, "restart budget exhausted"),
        }
    }

    fn mark_crashed(&self, process: &ManagedProcess, instance: &Instance, reason: &str) {
        process.state().crashed = true;
        process.mark_unhealthy(process.health().consecutive_failures + 1);
        self.inner.events.publish(EventKind::Crashed, process.id(), Some(&instance.id), json!({ "reason": reason }));
        tracing::warn!(process_id = %process.id(), %reason, "process crashed");
    }

    fn schedule_restart(&self, process: Arc<ManagedProcess>, instance_id: String, delay: Duration) {
        let weak = self.weak();
        let mut closing = self.inner.closing.subscribe();
        tokio::spawn(async move {
            tokio::select! {
                () = tokio::time::sleep(delay) => {}
                _ = closing.wait_for(|closed| *closed) => return,
            }
            if let Some(manager) = Manager::from_weak(&weak) {
                manager.auto_restart(&process, &instance_id).await;
            }
        });
    }

    async fn auto_restart(&self, process: &Arc<ManagedProcess>, instance_id: &str) {
        let _guard = process.op_lock.lock().await;
        if process.state().removed || process.instance_id().as_deref() != Some(instance_id) {
            return;
        }
        if matches!(process.info().status, Status::Running | Status::Starting) {
            self.stop_instance(process).await;
        }
        process.state().restarts += 1;
        self.inner.events.publish(EventKind::Restarted, process.id(), Some(instance_id), Value::Null);
        if let Err(err) = self.start_instance(process) {
            tracing::warn!(process_id = %process.id(), %err, "auto-restart failed");
        }
    }

    fn schedule_expiry(&self, id: String, instance_id: String) {
        let ttl = self.exited_ttl();
        let weak = self.weak();
        let mut closing = self.inner.closing.subscribe();
        tokio::spawn(async move {
            tokio::select! {
                () = tokio::time::sleep(ttl) => {}
                _ = closing.wait_for(|closed| *closed) => return,
            }
            let Some(manager) = Manager::from_weak(&weak) else { return };
            if let Some(process) = manager.get(&id)
                && process.instance_id().as_deref() == Some(instance_id.as_str())
                && manager.is_expired(&process.info())
            {
                let _ = manager.remove(&id, false).await;
            }
        });
    }

    fn is_expired(&self, info: &Info) -> bool {
        let Some(exited_at) = info.exited_at.filter(|_| info.status.is_finished()) else { return false };
        let Ok(ttl) = jiff::SignedDuration::try_from(self.exited_ttl()) else { return false };
        Timestamp::now().duration_since(exited_at) >= ttl
    }

    fn spawn_housekeeping(&self) {
        let manager = self.clone();
        tokio::spawn(async move {
            manager.sweep_expired().await;
            manager.evict_exited().await;
        });
    }

    async fn sweep_expired(&self) {
        let victims: Vec<String> =
            self.list().into_iter().filter(|process| self.is_expired(&process.info())).map(|process| process.id().to_owned()).collect();
        for id in victims {
            let _ = self.remove(&id, false).await;
        }
    }

    async fn evict_exited(&self) {
        let Some(cap) = self.inner.options.max_exited else { return };
        let mut finished: Vec<(Option<Timestamp>, String)> = self
            .list()
            .into_iter()
            .map(|process| process.info())
            .filter(|info| info.status.is_finished())
            .map(|info| (info.exited_at, info.id))
            .collect();
        if finished.len() <= cap {
            return;
        }
        finished.sort();
        let excess = finished.len() - cap;
        for (_, id) in finished.into_iter().take(excess) {
            let _ = self.remove(&id, false).await;
        }
    }
}

async fn watch_exit(
    weak: Weak<Inner>,
    process: Arc<ManagedProcess>,
    instance: Arc<Instance>,
    exit: BoxFuture<'static, ExitOutcome>,
    readers: Vec<JoinHandle<()>>,
) {
    let outcome = exit.await;
    instance.close_stdin();
    let _ = tokio::time::timeout(READER_DRAIN, join_all(readers)).await;
    instance.release_terminal();
    let oom = instance.oom_killed();
    instance.release_cgroup();
    let stopped = instance.stop_requested();
    let outcome = if cfg!(windows) && outcome.signal.is_none() && instance.was_forced() {
        ExitOutcome { code: -1, signal: Some(Signal::Kill.name().to_owned()) }
    } else {
        outcome
    };
    instance.update(|snapshot| {
        snapshot.status = if stopped { Status::Stopped } else { Status::Exited };
        snapshot.exited_at = Some(Timestamp::now());
        snapshot.exit_code = Some(outcome.code);
        snapshot.exit_signal = outcome.signal.clone();
    });
    instance.finish();
    let Some(manager) = Manager::from_weak(&weak) else { return };
    manager.record(&process, &instance);
    if oom {
        manager.inner.events.publish(EventKind::Crashed, process.id(), Some(&instance.id), json!({ "reason": "oom" }));
        tracing::warn!(process_id = %process.id(), "process killed by OOM");
    }
    manager.after_exit(&process, &instance, &outcome);
}

async fn supervise_health(weak: Weak<Inner>, process: Arc<ManagedProcess>, instance: Arc<Instance>) {
    let supervision = process.supervision();
    if !health::wait_ready(&process, &instance, &supervision).await {
        return;
    }
    process.set_ready(true);
    let spec = supervision.spec.health.clone();
    if !spec.is_enabled() {
        return;
    }
    let mut closing = match Manager::from_weak(&weak) {
        Some(manager) => manager.inner.closing.subscribe(),
        None => return,
    };
    loop {
        tokio::select! {
            () = tokio::time::sleep(spec.interval()) => {}
            () = instance.wait_done() => return,
            _ = closing.wait_for(|closed| *closed) => return,
        }
        let (ok, latency) = health::probe(&spec).await;
        let failures = process.record_health(ok, latency);
        let Some(manager) = Manager::from_weak(&weak) else { return };
        if ok {
            manager.inner.events.publish(EventKind::Healthy, process.id(), Some(&instance.id), Value::Null);
            continue;
        }
        if failures >= spec.failure_threshold() {
            process.mark_unhealthy(failures);
            manager.inner.events.publish(
                EventKind::Unhealthy,
                process.id(),
                Some(&instance.id),
                json!({ "consecutive_failures": failures }),
            );
            tracing::warn!(process_id = %process.id(), failures, "process failed health check");
            if matches!(process.restart_policy(), RestartPolicy::Always | RestartPolicy::OnFailure) {
                manager.schedule_restart(Arc::clone(&process), instance.id.clone(), Duration::ZERO);
            }
            return;
        }
    }
}

async fn watch_adopted(weak: Weak<Inner>, process: Arc<ManagedProcess>, instance: Arc<Instance>) {
    let mut closing = match Manager::from_weak(&weak) {
        Some(manager) => manager.inner.closing.subscribe(),
        None => return,
    };
    loop {
        tokio::select! {
            () = tokio::time::sleep(ADOPTED_POLL) => {}
            _ = closing.wait_for(|closed| *closed) => {
                instance.update(|snapshot| snapshot.status = Status::Stopped);
                instance.finish();
                return;
            }
        }
        if instance.pid().is_some_and(pid_alive) {
            continue;
        }
        let stopped = instance.stop_requested();
        instance.update(|snapshot| {
            snapshot.status = if stopped { Status::Stopped } else { Status::Exited };
            snapshot.exited_at = Some(Timestamp::now());
            snapshot.exit_code = Some(-1);
        });
        instance.finish();
        let Some(manager) = Manager::from_weak(&weak) else { return };
        manager.record(&process, &instance);
        let kind = if stopped { EventKind::Stopped } else { EventKind::Exited };
        manager.inner.events.publish(kind, process.id(), Some(&instance.id), json!({ "exit_code": -1, "adopted": true }));
        manager.schedule_expiry(process.id().to_owned(), instance.id.clone());
        manager.spawn_housekeeping();
        return;
    }
}

fn new_id(prefix: &str) -> String {
    static FALLBACK: AtomicU64 = AtomicU64::new(0);
    match getrandom::u64() {
        Ok(value) => format!("{prefix}{value:016x}"),
        Err(_) => format!("{prefix}{}", FALLBACK.fetch_add(1, Ordering::SeqCst) + 1),
    }
}

fn deliver(instance: Option<&Instance>, pid: u32, signal: Signal) -> Result<(), Error> {
    signal_group(pid, signal)?;
    if cfg!(windows)
        && let Some(instance) = instance
    {
        instance.mark_forced();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::new_id;

    #[test]
    fn ids_have_prefix_and_sixteen_hex_digits() {
        let id = new_id("proc_");
        assert!(id.starts_with("proc_"));
        assert_eq!(id.len(), 21);
        assert!(id[5..].chars().all(|ch| ch.is_ascii_hexdigit()));
        assert_ne!(new_id("run_"), new_id("run_"));
    }
}
