mod convert;
mod detect;
mod duration;
mod env;
mod limits;
mod model;
mod modes;
mod profile;
mod redact;
mod resolve;
mod security;
mod validate;

pub use convert::{Normalized, normalize, to_toml};
pub use detect::{DetectedApp, detect, sha256_hex, signature};
pub use duration::{Duration, format_duration, parse_duration};
pub use env::{EnvLayer, EnvVars, capture_shell_env, is_secret_key, merge_env, parse_env_file, parse_env_text, parse_nul_env, redact_env};
pub use limits::{parse_cpu, parse_memory_size};
pub use model::{
    AlertRule, App, Check, DEFAULT_BACKOFF_SECONDS, DEFAULT_WATCH_DEBOUNCE, EnvSource, HealthCheck, HttpConfig, Limits, LogForward,
    Logging, Mode, PortDecl, ProjectConfig, ProjectSection, Restart, RuntimeConfig, SecurityConfig, Watch,
};
pub use modes::{LabeledEnvSource, ResolvedApp, expand_port_templates, port_template_names};
pub use profile::{Profile, Registry, Rule};
pub use redact::Redactor;
pub use resolve::{AppChange, ChangeKind, Layer, Resolved, deprecation_warnings, diff_app, merge_app, plan, resolve};
pub use validate::{Format, ValidationError, detect_format, parse, valid_name, validate};

pub const JSON_SCHEMA: &str = include_str!("../assets/jack-ketch.v3.json");
