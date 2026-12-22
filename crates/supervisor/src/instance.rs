use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use portable_pty::PtySize;
use tokio::sync::watch;

use crate::cgroup::{Cgroup, Usage};
use crate::spawn::{SharedMaster, StdinSender};
use crate::tape::OutputTape;
use crate::{Error, Snapshot, Status};

pub(crate) struct Instance {
    pub id: String,
    pub entry_from: u64,
    pub grace: Duration,
    pub tape: Option<Arc<OutputTape>>,
    pub cgroup: Option<Cgroup>,
    snapshot: watch::Sender<Snapshot>,
    done: watch::Sender<bool>,
    stop_requested: AtomicBool,
    forced: AtomicBool,
    stdin: Mutex<Option<StdinSender>>,
    master: Mutex<Option<SharedMaster>>,
    oom_baseline: AtomicU64,
}

impl Instance {
    pub fn new(id: String, entry_from: u64, grace: Duration, tape: Option<Arc<OutputTape>>, cgroup: Option<Cgroup>) -> Self {
        Self {
            id,
            entry_from,
            grace,
            tape,
            cgroup,
            snapshot: watch::Sender::new(Snapshot { status: Status::Starting, ..Snapshot::default() }),
            done: watch::Sender::new(false),
            stop_requested: AtomicBool::new(false),
            forced: AtomicBool::new(false),
            stdin: Mutex::new(None),
            master: Mutex::new(None),
            oom_baseline: AtomicU64::new(0),
        }
    }

    pub fn adopted(id: String, snapshot: Snapshot, grace: Duration) -> Self {
        let instance = Self::new(id, 0, grace, None, None);
        instance.snapshot.send_replace(snapshot);
        instance
    }

    pub fn snapshot(&self) -> Snapshot {
        self.snapshot.borrow().clone()
    }

    pub fn update(&self, change: impl FnOnce(&mut Snapshot)) {
        self.snapshot.send_modify(change);
    }

    pub fn pid(&self) -> Option<u32> {
        self.snapshot.borrow().pid
    }

    pub fn attach(&self, stdin: StdinSender, master: Option<SharedMaster>) {
        *lock(&self.stdin) = Some(stdin);
        *lock(&self.master) = master;
        if let Some(cgroup) = &self.cgroup {
            self.oom_baseline.store(cgroup.oom_kills(), Ordering::SeqCst);
        }
    }

    pub fn finish(&self) {
        self.done.send_replace(true);
    }

    pub fn is_done(&self) -> bool {
        *self.done.borrow()
    }

    pub async fn wait_done(&self) {
        let mut done = self.done.subscribe();
        let _ = done.wait_for(|finished| *finished).await;
    }

    pub fn request_stop(&self) {
        self.stop_requested.store(true, Ordering::SeqCst);
    }

    pub fn stop_requested(&self) -> bool {
        self.stop_requested.load(Ordering::SeqCst)
    }

    pub fn mark_forced(&self) {
        self.forced.store(true, Ordering::SeqCst);
    }

    pub fn was_forced(&self) -> bool {
        self.forced.load(Ordering::SeqCst)
    }

    pub fn send_stdin(&self, data: &[u8]) -> Result<(), Error> {
        let guard = lock(&self.stdin);
        let sender = guard.as_ref().ok_or(Error::StdinClosed)?;
        sender.send(data.to_vec()).map_err(|_| Error::StdinClosed)
    }

    pub fn close_stdin(&self) {
        lock(&self.stdin).take();
    }

    pub fn has_terminal(&self) -> bool {
        self.tape.is_some()
    }

    pub fn resize(&self, rows: u16, cols: u16) -> Result<(), String> {
        let guard = lock(&self.master);
        let master = guard.as_ref().ok_or_else(|| "no terminal".to_owned())?;
        let size = PtySize { rows: rows.max(1), cols: cols.max(1), pixel_width: 0, pixel_height: 0 };
        lock(master).resize(size).map_err(|err| err.to_string())
    }

    pub fn release_terminal(&self) {
        lock(&self.master).take();
    }

    pub fn usage(&self) -> Option<Usage> {
        self.cgroup.as_ref().map(Cgroup::usage)
    }

    pub fn oom_killed(&self) -> bool {
        self.cgroup.as_ref().is_some_and(|cgroup| cgroup.oom_kills() > self.oom_baseline.load(Ordering::SeqCst))
    }

    pub fn release_cgroup(&self) {
        if let Some(cgroup) = &self.cgroup {
            cgroup.remove();
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}
