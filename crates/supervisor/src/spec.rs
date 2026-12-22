use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::Error;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RestartPolicy {
    #[default]
    Never,
    OnFailure,
    Always,
}

impl RestartPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Never => "never",
            Self::OnFailure => "on-failure",
            Self::Always => "always",
        }
    }
}

impl FromStr for RestartPolicy {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "never" => Ok(Self::Never),
            "on-failure" => Ok(Self::OnFailure),
            "always" => Ok(Self::Always),
            other => Err(Error::InvalidPolicy(other.to_owned())),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HealthSpec {
    pub http: Option<String>,
    pub tcp: Option<String>,
    pub interval: Option<Duration>,
    pub timeout: Option<Duration>,
    pub failure_threshold: Option<u32>,
}

impl HealthSpec {
    pub fn is_enabled(&self) -> bool {
        self.http.is_some() || self.tcp.is_some()
    }

    pub fn interval(&self) -> Duration {
        self.interval.filter(|d| !d.is_zero()).unwrap_or(Duration::from_secs(10))
    }

    pub fn timeout(&self) -> Duration {
        self.timeout.filter(|d| !d.is_zero()).unwrap_or(Duration::from_secs(3))
    }

    pub fn failure_threshold(&self) -> u32 {
        self.failure_threshold.filter(|n| *n > 0).unwrap_or(3)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RestartSpec {
    pub policy: RestartPolicy,
    pub backoff: Vec<Duration>,
    pub max_restarts: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Supervision {
    pub readiness: Vec<String>,
    pub health: HealthSpec,
    pub restart: RestartSpec,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ResourceLimits {
    pub cpu_quota: Option<f64>,
    pub memory_bytes: Option<u64>,
}

impl ResourceLimits {
    pub fn is_enabled(&self) -> bool {
        self.cpu_quota.is_some_and(|q| q > 0.0) || self.memory_bytes.is_some_and(|m| m > 0)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Io {
    #[default]
    Pipes,
    Pty {
        rows: u16,
        cols: u16,
    },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct StartSpec {
    pub command: String,
    pub args: Vec<String>,
    pub workdir: PathBuf,
    pub env: Option<Vec<(String, String)>>,
    pub app: Option<String>,
    pub mode: Option<String>,
    pub profile: String,
    pub grace: Option<Duration>,
    pub supervision: Supervision,
    pub limits: ResourceLimits,
    pub io: Io,
}

impl StartSpec {
    pub fn new(command: impl Into<String>, args: impl IntoIterator<Item = impl Into<String>>, workdir: impl Into<PathBuf>) -> Self {
        Self { command: command.into(), args: args.into_iter().map(Into::into).collect(), workdir: workdir.into(), ..Self::default() }
    }

    pub(crate) fn validate(&self) -> Result<(), Error> {
        if self.command.trim().is_empty() {
            return Err(Error::EmptyCommand);
        }
        let dir = if self.workdir.as_os_str().is_empty() { PathBuf::from(".") } else { self.workdir.clone() };
        let path = dir.display().to_string();
        match std::fs::metadata(&dir) {
            Ok(meta) if meta.is_dir() => Ok(()),
            Ok(_) => Err(Error::Workdir { path, reason: "not a directory".into() }),
            Err(err) => Err(Error::Workdir { path, reason: err.to_string() }),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct CompiledSupervision {
    pub spec: Supervision,
    pub readiness: Vec<Regex>,
}

impl CompiledSupervision {
    pub fn compile(spec: &Supervision) -> Self {
        let readiness = spec.readiness.iter().filter_map(|pattern| Regex::new(pattern).ok()).collect();
        Self { spec: spec.clone(), readiness }
    }

    pub fn is_ready_line(&self, line: &str) -> bool {
        self.readiness.iter().any(|pattern| pattern.is_match(line))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_round_trips() {
        for policy in [RestartPolicy::Never, RestartPolicy::OnFailure, RestartPolicy::Always] {
            assert_eq!(policy.as_str().parse::<RestartPolicy>(), Ok(policy));
        }
        assert_eq!("sometimes".parse::<RestartPolicy>(), Err(Error::InvalidPolicy("sometimes".into())));
    }

    #[test]
    fn health_defaults() {
        let health = HealthSpec::default();
        assert!(!health.is_enabled());
        assert_eq!(health.interval(), Duration::from_secs(10));
        assert_eq!(health.timeout(), Duration::from_secs(3));
        assert_eq!(health.failure_threshold(), 3);
    }

    #[test]
    fn invalid_readiness_patterns_are_skipped() {
        let compiled =
            CompiledSupervision::compile(&Supervision { readiness: vec!["(".into(), "listening on".into()], ..Supervision::default() });
        assert_eq!(compiled.readiness.len(), 1);
        assert!(compiled.is_ready_line("server listening on :3000"));
    }

    #[test]
    fn validation() {
        assert_eq!(StartSpec::new("", Vec::<String>::new(), ".").validate(), Err(Error::EmptyCommand));
        assert!(matches!(StartSpec::new("x", Vec::<String>::new(), "/definitely/missing").validate(), Err(Error::Workdir { .. })));
        assert!(matches!(StartSpec::new("x", Vec::<String>::new(), "Cargo.toml").validate(), Err(Error::Workdir { .. })));
        assert_eq!(StartSpec::new("x", Vec::<String>::new(), "").validate(), Ok(()));
    }

    #[test]
    fn limits_enabled_only_for_positive_values() {
        assert!(!ResourceLimits::default().is_enabled());
        assert!(!ResourceLimits { cpu_quota: Some(0.0), memory_bytes: Some(0) }.is_enabled());
        assert!(ResourceLimits { cpu_quota: Some(0.5), memory_bytes: None }.is_enabled());
    }
}
