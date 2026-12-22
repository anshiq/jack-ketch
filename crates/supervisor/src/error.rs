#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("process {0:?} not found")]
    NotFound(String),
    #[error("process {0:?} is not running")]
    NotRunning(String),
    #[error("stdin is closed")]
    StdinClosed,
    #[error("command must not be empty")]
    EmptyCommand,
    #[error("workdir {path:?}: {reason}")]
    Workdir { path: String, reason: String },
    #[error("start {command:?}: {reason}")]
    Spawn { command: String, reason: String },
    #[error("process {id:?} is {status}; use force=true to stop and remove it")]
    Busy { id: String, status: String },
    #[error("invalid restart policy {0:?} (want never|on-failure|always)")]
    InvalidPolicy(String),
    #[error("unsupported signal {0:?} (allowed: SIGINT, SIGTERM, SIGHUP, SIGQUIT, SIGUSR1, SIGUSR2, SIGKILL)")]
    UnknownSignal(String),
    #[error("process {0:?} has no terminal")]
    NoTerminal(String),
    #[error("signal delivery failed: {0}")]
    Signal(String),
    #[error("timed out after {0:?}")]
    Timeout(std::time::Duration),
}
