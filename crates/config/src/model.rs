use std::collections::BTreeMap;
use std::fmt;

use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use crate::{Duration, EnvVars};

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ProjectConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
    #[serde(skip_serializing_if = "ProjectSection::is_empty")]
    pub project: ProjectSection,
    #[serde(skip_serializing_if = "RuntimeConfig::is_empty")]
    pub runtime: RuntimeConfig,
    #[serde(skip_serializing_if = "Logging::is_empty")]
    pub logging: Logging,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub alerts: Vec<AlertRule>,
    pub apps: BTreeMap<String, App>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ProjectSection {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl ProjectSection {
    pub fn is_empty(&self) -> bool {
        self.name.is_none()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Logging {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub redact: Vec<String>,
}

impl Logging {
    pub fn is_empty(&self) -> bool {
        self.redact.is_empty()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AlertRule {
    pub pattern: String,
    #[serde(skip_serializing_if = "is_false")]
    pub regex: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub message: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RuntimeConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_buffer_lines: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shutdown_timeout: Option<Duration>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_grace: Option<Duration>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_log_lines: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_log_bytes: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_exited_processes: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exited_ttl: Option<Duration>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_store: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub db_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub db_max_age_days: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub db_max_mb: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell_env: Option<String>,
    #[serde(skip_serializing_if = "EnvVars::is_empty")]
    pub env: EnvVars,
    #[serde(skip_serializing_if = "SecurityConfig::is_empty")]
    pub security: SecurityConfig,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metrics: Option<String>,
    #[serde(skip_serializing_if = "LogForward::is_empty")]
    pub log_forward: LogForward,
    #[serde(skip_serializing_if = "is_false")]
    pub daemon: bool,
    #[serde(skip_serializing_if = "HttpConfig::is_empty")]
    pub http: HttpConfig,
}

impl RuntimeConfig {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub fn log_buffer_lines(&self) -> usize {
        self.log_buffer_lines.filter(|n| *n > 0).map_or(10_000, |n| n as usize)
    }

    pub fn shutdown_timeout(&self) -> std::time::Duration {
        self.shutdown_timeout.filter(|d| !d.is_zero()).map_or(std::time::Duration::from_secs(5), Duration::get)
    }

    pub fn stop_grace(&self) -> std::time::Duration {
        self.stop_grace.filter(|d| !d.is_zero()).map_or(std::time::Duration::from_secs(5), Duration::get)
    }

    pub fn max_log_lines(&self) -> usize {
        self.max_log_lines.filter(|n| *n > 0).map_or(2000, |n| n as usize)
    }

    pub fn max_log_bytes(&self) -> usize {
        self.max_log_bytes.filter(|n| *n > 0).map_or(512 * 1024, |n| n as usize)
    }

    pub fn max_exited_processes(&self) -> usize {
        self.max_exited_processes.filter(|n| *n > 0).map_or(50, |n| n as usize)
    }

    pub fn exited_ttl(&self) -> std::time::Duration {
        self.exited_ttl.filter(|d| !d.is_zero()).map_or(std::time::Duration::from_secs(300), Duration::get)
    }

    pub fn log_store(&self) -> &str {
        self.log_store.as_deref().filter(|store| !store.is_empty()).unwrap_or("memory")
    }

    pub fn db_max_age_days(&self) -> u32 {
        self.db_max_age_days.unwrap_or(7)
    }

    pub fn db_max_mb(&self) -> u64 {
        self.db_max_mb.unwrap_or(512)
    }

    pub fn shell_env(&self) -> &str {
        self.shell_env.as_deref().filter(|mode| !mode.is_empty()).unwrap_or("login")
    }

    pub fn overlay(&mut self, other: &Self) {
        macro_rules! take {
            ($($field:ident),*) => {
                $(if other.$field.is_some() { self.$field.clone_from(&other.$field); })*
            };
        }
        take!(
            log_buffer_lines,
            shutdown_timeout,
            stop_grace,
            max_log_lines,
            max_log_bytes,
            max_exited_processes,
            exited_ttl,
            log_store,
            db_path,
            db_max_age_days,
            db_max_mb,
            shell_env,
            metrics
        );
        if !other.env.is_empty() {
            self.env = other.env.clone();
        }
        if !other.security.is_empty() {
            self.security = other.security.clone();
        }
        if !other.log_forward.is_empty() {
            self.log_forward = other.log_forward.clone();
        }
        if other.daemon {
            self.daemon = true;
        }
        if !other.http.is_empty() {
            self.http = other.http.clone();
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LogForward {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub otlp: Option<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub stdout: bool,
}

impl LogForward {
    pub fn is_empty(&self) -> bool {
        self.otlp.is_none() && !self.stdout
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct HttpConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub addr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

impl HttpConfig {
    pub fn is_empty(&self) -> bool {
        self.addr.is_none() && self.token.is_none()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SecurityConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allowed_commands: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allowed_workdirs: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_pid_attach: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_stdin: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reveal_secrets: Option<bool>,
}

impl SecurityConfig {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct HealthCheck {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tcp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interval: Option<Duration>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<Duration>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure_threshold: Option<u32>,
}

impl HealthCheck {
    pub fn interval(&self) -> std::time::Duration {
        self.interval.filter(|d| !d.is_zero()).map_or(std::time::Duration::from_secs(10), Duration::get)
    }

    pub fn timeout(&self) -> std::time::Duration {
        self.timeout.filter(|d| !d.is_zero()).map_or(std::time::Duration::from_secs(3), Duration::get)
    }

    pub fn failure_threshold(&self) -> u32 {
        self.failure_threshold.filter(|n| *n > 0).unwrap_or(3)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Restart {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backoff: Option<Vec<Duration>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_restarts: Option<u32>,
}

pub const DEFAULT_BACKOFF_SECONDS: [u64; 5] = [1, 2, 5, 15, 60];

impl Restart {
    pub fn policy(&self) -> &str {
        self.policy.as_deref().filter(|policy| !policy.is_empty()).unwrap_or("never")
    }

    pub fn backoff(&self) -> Vec<std::time::Duration> {
        match &self.backoff {
            Some(steps) if !steps.is_empty() => steps.iter().map(|step| step.get()).collect(),
            _ => DEFAULT_BACKOFF_SECONDS.iter().map(|secs| std::time::Duration::from_secs(*secs)).collect(),
        }
    }

    pub fn max_restarts(&self) -> u32 {
        self.max_restarts.filter(|n| *n > 0).unwrap_or(10)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Limits {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct EnvSource {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub optional: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vars: Option<EnvVars>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Check {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tcp: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expect_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expect_contains: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<Duration>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
}

impl Check {
    pub fn method(&self) -> String {
        self.method.as_deref().filter(|method| !method.is_empty()).unwrap_or("GET").to_ascii_uppercase()
    }

    pub fn timeout(&self) -> std::time::Duration {
        self.timeout.filter(|d| !d.is_zero()).map_or(std::time::Duration::from_secs(10), Duration::get)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct PortDecl {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<u16>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Watch {
    pub paths: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ignore: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub debounce: Option<Duration>,
}

pub const DEFAULT_WATCH_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(300);

impl Watch {
    pub fn is_enabled(&self) -> bool {
        !self.paths.is_empty()
    }

    pub fn debounce(&self) -> std::time::Duration {
        self.debounce.filter(|d| !d.is_zero()).map_or(DEFAULT_WATCH_DEBOUNCE, Duration::get)
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum OneOrMany {
    One(String),
    Many(Vec<String>),
}

impl From<OneOrMany> for Vec<String> {
    fn from(value: OneOrMany) -> Self {
        match value {
            OneOrMany::One(one) => vec![one],
            OneOrMany::Many(many) => many,
        }
    }
}

impl<'de> Deserialize<'de> for Watch {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct WatchVisitor;

        impl<'de> Visitor<'de> for WatchVisitor {
            type Value = Watch;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a path, a list of paths or a table with paths, ignore and debounce")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Watch, E> {
                Ok(Watch { paths: vec![value.to_owned()], ..Watch::default() })
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Watch, A::Error> {
                let mut paths = Vec::new();
                while let Some(path) = seq.next_element::<String>()? {
                    paths.push(path);
                }
                Ok(Watch { paths, ..Watch::default() })
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Watch, A::Error> {
                let mut watch = Watch::default();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "paths" => watch.paths = map.next_value::<OneOrMany>()?.into(),
                        "ignore" => watch.ignore = map.next_value::<OneOrMany>()?.into(),
                        "debounce" => watch.debounce = Some(map.next_value()?),
                        other => return Err(de::Error::unknown_field(other, &["paths", "ignore", "debounce"])),
                    }
                }
                Ok(watch)
            }
        }

        deserializer.deserialize_any(WatchVisitor)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Mode {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workdir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<EnvVars>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env_sources: Option<Vec<EnvSource>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub readiness: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub health_check: Option<HealthCheck>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restart: Option<Restart>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checks: Option<Vec<Check>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct App {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workdir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<EnvVars>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env_sources: Option<Vec<EnvSource>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub readiness: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lifetime: Option<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub autostart: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reload: Option<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub pty: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub depends_on: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub health_check: Option<HealthCheck>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restart: Option<Restart>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limits: Option<Limits>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub watch: Option<Watch>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ports: Option<BTreeMap<String, PortDecl>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checks: Option<Vec<Check>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub modes: BTreeMap<String, Mode>,
}

impl App {
    pub fn lifetime(&self) -> &str {
        self.lifetime.as_deref().filter(|value| !value.is_empty()).unwrap_or("persistent")
    }

    pub fn reload(&self) -> &str {
        self.reload.as_deref().filter(|value| !value.is_empty()).unwrap_or("manual")
    }

    pub fn command(&self) -> &[String] {
        self.command.as_deref().unwrap_or_default()
    }

    pub fn workdir(&self) -> &str {
        self.workdir.as_deref().unwrap_or_default()
    }

    pub fn readiness(&self) -> &[String] {
        self.readiness.as_deref().unwrap_or_default()
    }

    pub fn depends_on(&self) -> &[String] {
        self.depends_on.as_deref().unwrap_or_default()
    }

    pub fn checks(&self) -> &[Check] {
        self.checks.as_deref().unwrap_or_default()
    }

    pub fn env_sources(&self) -> &[EnvSource] {
        self.env_sources.as_deref().unwrap_or_default()
    }

    pub fn restart(&self) -> Restart {
        self.restart.clone().unwrap_or_default()
    }

    pub fn health_check(&self) -> HealthCheck {
        self.health_check.clone().unwrap_or_default()
    }

    pub fn mode_names(&self) -> Vec<&str> {
        self.modes.keys().map(String::as_str).collect()
    }
}
