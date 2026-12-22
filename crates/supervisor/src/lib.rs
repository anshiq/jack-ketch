mod backoff;
#[cfg(not(windows))]
mod cgroup;
#[cfg(windows)]
#[path = "job.rs"]
mod cgroup;
mod error;
mod health;
mod instance;
mod lines;
mod manager;
mod process;
#[cfg(not(windows))]
pub mod procfs;
#[cfg(windows)]
#[path = "procfs_windows.rs"]
pub mod procfs;
mod signal;
mod spawn;
mod spec;
mod status;
mod tape;

pub use cgroup::Usage;
pub use error::Error;
pub use manager::{AdoptRecord, Manager, Options};
pub use process::ManagedProcess;
pub use signal::{Signal, pid_alive};
pub use spec::{HealthSpec, Io, ResourceLimits, RestartPolicy, RestartSpec, StartSpec, Supervision};
pub use status::{BackoffInfo, HealthSnapshot, HealthState, Info, Snapshot, Status};
pub use tape::{OutputTape, TapeChunk};
