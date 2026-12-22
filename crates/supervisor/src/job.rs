use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use win32job::{ExtendedLimitInfo, Job};

use crate::spec::ResourceLimits;

pub(crate) const ALWAYS: bool = true;

type Slot = Arc<Mutex<Option<Job>>>;

static JOBS: LazyLock<Mutex<HashMap<u32, Slot>>> = LazyLock::new(Mutex::default);

fn registry() -> MutexGuard<'static, HashMap<u32, Slot>> {
    JOBS.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub memory_bytes: u64,
    pub cpu_nanos: u64,
}

pub(crate) struct Cgroup {
    job: Slot,
    pid: Mutex<Option<u32>>,
}

impl std::fmt::Debug for Cgroup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cgroup").field("pid", &self.pid).finish_non_exhaustive()
    }
}

impl Cgroup {
    pub fn create(_process_id: &str, limits: &ResourceLimits) -> Result<Self, String> {
        let mut info = ExtendedLimitInfo::new();
        info.limit_kill_on_job_close();
        if let Some(bytes) = limits.memory_bytes.filter(|bytes| *bytes > 0) {
            let max = usize::try_from(bytes).unwrap_or(usize::MAX);
            info.limit_working_memory((1 << 20).min(max), max);
        }
        let job = Job::create_with_limit_info(&info).map_err(|err| format!("create job object: {err}"))?;
        Ok(Self { job: Arc::new(Mutex::new(Some(job))), pid: Mutex::new(None) })
    }

    pub fn wrap(&self, command: &str, args: &[String]) -> (String, Vec<String>) {
        (command.to_owned(), args.to_vec())
    }

    pub fn attach(&self, pid: u32, handle: Option<isize>) {
        let Some(handle) = handle else { return };
        if let Some(job) = self.job.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref()
            && let Err(err) = job.assign_process(handle)
        {
            tracing::warn!(pid, %err, "could not place the process in its job object; stopping it will not reach its children");
            return;
        }
        *self.pid.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(pid);
        registry().insert(pid, Arc::clone(&self.job));
    }

    pub fn usage(&self) -> Usage {
        let pid = *self.pid.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        pid.map(crate::procfs::tree_usage).unwrap_or_default()
    }

    pub fn oom_kills(&self) -> u64 {
        0
    }

    pub fn remove(&self) {
        if let Some(pid) = self.pid.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
            registry().remove(&pid);
        }
        self.job.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
    }
}

pub(crate) fn kill_tree(pid: u32) -> bool {
    let Some(slot) = registry().get(&pid).cloned() else { return false };
    slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take().is_some()
}
