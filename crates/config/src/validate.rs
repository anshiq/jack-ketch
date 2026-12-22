use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;

use crate::model::{App, Check, EnvSource, ProjectConfig, Watch};

const MIN_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(50);
const MAX_DEBOUNCE: std::time::Duration = std::time::Duration::from_secs(60);
const HTTP_METHODS: [&str; 7] = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"];

fn compile(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|err| panic!("built-in pattern {pattern:?}: {err}"))
}

static NAME: LazyLock<Regex> = LazyLock::new(|| compile(r"^[A-Za-z0-9][A-Za-z0-9_.-]{0,62}$"));
static ENV_KEY: LazyLock<Regex> = LazyLock::new(|| compile(r"^[A-Za-z_][A-Za-z0-9_.-]*$"));

pub fn valid_name(name: &str) -> bool {
    NAME.is_match(name)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ValidationError {
    pub line: usize,
    pub column: usize,
    pub path: String,
    pub message: String,
}

impl ValidationError {
    pub fn message(message: impl Into<String>) -> Self {
        Self { message: message.into(), ..Self::default() }
    }
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.path.is_empty() {
            write!(f, "line {} col {}: {}", self.line, self.column, self.message)
        } else {
            write!(f, "{} (line {} col {}: {})", self.path, self.line, self.column, self.message)
        }
    }
}

impl std::error::Error for ValidationError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Toml,
    Yaml,
}

pub fn detect_format(text: &str) -> Format {
    if text.trim().is_empty() || toml::from_str::<toml::Table>(text).is_ok() {
        return Format::Toml;
    }
    match serde_saphyr::from_str::<serde_json::Value>(text) {
        Ok(serde_json::Value::Object(_)) => Format::Yaml,
        _ => Format::Toml,
    }
}

pub(crate) fn line_col(text: &str, offset: usize) -> (usize, usize) {
    let before = &text[..offset.min(text.len())];
    let line = before.matches('\n').count() + 1;
    let column = before.rfind('\n').map_or(before.chars().count(), |nl| before[nl + 1..].chars().count()) + 1;
    (line, column)
}

pub fn deserialize(text: &str) -> Result<(ProjectConfig, Format), Vec<ValidationError>> {
    if text.trim().is_empty() {
        return Ok((ProjectConfig::default(), Format::Toml));
    }
    match detect_format(text) {
        Format::Toml => toml::from_str::<ProjectConfig>(text).map(|config| (config, Format::Toml)).map_err(|err| {
            let (line, column) = err.span().map_or((0, 0), |span| line_col(text, span.start));
            vec![ValidationError { line, column, path: String::new(), message: err.message().trim().to_owned() }]
        }),
        Format::Yaml => serde_saphyr::from_str::<ProjectConfig>(text)
            .map(|config| (config, Format::Yaml))
            .map_err(|err| vec![ValidationError::message(err.to_string().lines().next().unwrap_or_default().to_owned())]),
    }
}

pub fn parse(text: &str) -> Result<ProjectConfig, Vec<ValidationError>> {
    let (config, format) = deserialize(text)?;
    let errors = check(&config, &Locator::new(text, format));
    if errors.is_empty() { Ok(config) } else { Err(errors) }
}

pub fn validate(text: &str) -> Vec<ValidationError> {
    parse(text).err().unwrap_or_default()
}

pub(crate) struct Locator<'a> {
    text: &'a str,
    document: Option<toml_edit::Document<&'a str>>,
}

impl<'a> Locator<'a> {
    pub(crate) fn new(text: &'a str, format: Format) -> Self {
        let document = if format == Format::Toml { toml_edit::Document::parse(text).ok() } else { None };
        Self { text, document }
    }

    fn at(&self, path: &[&str]) -> (usize, usize) {
        if let Some(document) = &self.document {
            let mut table: &dyn toml_edit::TableLike = document.as_table();
            for (index, segment) in path.iter().enumerate() {
                let Some((key, item)) = table.get_key_value(segment) else { return (0, 0) };
                if index + 1 == path.len() {
                    return key.span().or_else(|| item.span()).map_or((0, 0), |span| line_col(self.text, span.start));
                }
                let Some(next) = item.as_table_like() else { return (0, 0) };
                table = next;
            }
            return (0, 0);
        }
        let Some(last) = path.last() else { return (0, 0) };
        self.text
            .lines()
            .enumerate()
            .find(|(_, line)| line.trim_start().strip_prefix(last).is_some_and(|rest| rest.trim_start().starts_with(':')))
            .map_or((0, 0), |(index, line)| (index + 1, line.len() - line.trim_start().len() + 1))
    }
}

struct Report<'a> {
    locator: &'a Locator<'a>,
    errors: Vec<ValidationError>,
}

impl Report<'_> {
    fn push(&mut self, location: &[&str], path: impl Into<String>, message: impl Into<String>) {
        let (line, column) = self.locator.at(location);
        self.errors.push(ValidationError { line, column, path: path.into(), message: message.into() });
    }
}

pub(crate) fn check(config: &ProjectConfig, locator: &Locator<'_>) -> Vec<ValidationError> {
    let mut report = Report { locator, errors: Vec::new() };
    for (name, app) in &config.apps {
        check_app(&mut report, name, app, &config.apps);
    }
    let mut seen_ports: HashMap<u16, String> = HashMap::new();
    for (name, app) in &config.apps {
        for (port_name, decl) in app.ports.iter().flatten() {
            let Some(port) = decl.default.filter(|port| *port != 0) else { continue };
            match seen_ports.get(&port) {
                Some(previous) => report.push(
                    &["apps", name, "ports"],
                    format!("apps.{name}.ports.{port_name}"),
                    format!("duplicate port {port} also used by {previous:?}"),
                ),
                None => {
                    seen_ports.insert(port, format!("{name}.{port_name}"));
                }
            }
        }
    }
    check_cycles(&mut report, &config.apps);
    report.errors
}

fn check_app(report: &mut Report<'_>, name: &str, app: &App, apps: &BTreeMap<String, App>) {
    let at = ["apps", name];
    if let Some(lifetime) = app.lifetime.as_deref().filter(|value| !matches!(*value, "" | "persistent" | "session")) {
        report.push(&at, format!("apps.{name}.lifetime"), format!("lifetime must be persistent|session, got {lifetime:?}"));
    }
    if let Some(reload) = app.reload.as_deref().filter(|value| !matches!(*value, "" | "manual" | "restart")) {
        report.push(&at, format!("apps.{name}.reload"), format!("reload must be manual|restart, got {reload:?}"));
    }
    for pattern in app.readiness() {
        if let Err(message) = check_pattern(pattern) {
            report.push(&at, format!("apps.{name}.readiness"), message);
        }
    }
    for dependency in app.depends_on() {
        if !apps.contains_key(dependency) {
            report.push(&at, format!("apps.{name}.depends_on"), format!("depends on unknown app {dependency:?}"));
        }
    }
    if !valid_name(name) {
        report.push(&at, format!("apps.{name}"), "app names use letters, digits, '.', '_' or '-' and start with a letter or digit");
    }
    for message in app.watch.as_ref().map(check_watch).unwrap_or_default() {
        report.push(&at, format!("apps.{name}.watch"), message);
    }
    for message in check_extensions(app) {
        report.push(&at, format!("apps.{name}"), message);
    }
}

fn check_pattern(pattern: &str) -> Result<(), String> {
    if pattern.is_empty() {
        return Err("empty readiness pattern".into());
    }
    Regex::new(pattern).map(drop).map_err(|err| format!("readiness pattern {pattern:?}: {err}"))
}

fn check_watch(watch: &Watch) -> Vec<String> {
    let mut out = Vec::new();
    if watch.paths.is_empty() && (!watch.ignore.is_empty() || watch.debounce.is_some_and(|d| !d.is_zero())) {
        out.push("watch needs at least one path".to_owned());
    }
    for path in &watch.paths {
        if path.trim().is_empty() {
            out.push("watch paths must not be empty".to_owned());
        } else if std::path::Path::new(path).has_root() {
            out.push(format!("watch path {path:?} must be relative to the app workdir"));
        }
    }
    for glob in &watch.ignore {
        if let Err(reason) = check_glob(glob) {
            out.push(format!("invalid watch ignore pattern {glob:?}: {reason}"));
        }
    }
    if let Some(debounce) = watch.debounce.map(|d| d.get()).filter(|d| !d.is_zero())
        && !(MIN_DEBOUNCE..=MAX_DEBOUNCE).contains(&debounce)
    {
        out.push(format!(
            "watch debounce must be between {} and {}, got {}",
            crate::format_duration(MIN_DEBOUNCE),
            crate::format_duration(MAX_DEBOUNCE),
            crate::format_duration(debounce)
        ));
    }
    out
}

pub(crate) fn check_glob(glob: &str) -> Result<(), &'static str> {
    let mut chars = glob.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                if chars.next().is_none() {
                    return Err("syntax error in pattern");
                }
            }
            '[' => {
                let mut closed = false;
                let mut first = true;
                for inner in chars.by_ref() {
                    if inner == ']' && !first {
                        closed = true;
                        break;
                    }
                    first = inner == '^' && first;
                }
                if !closed {
                    return Err("syntax error in pattern");
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn check_env_source(source: &EnvSource) -> Result<(), String> {
    let has_file = source.file.as_deref().is_some_and(|file| !file.trim().is_empty());
    let has_vars = source.vars.is_some();
    match (has_file, has_vars) {
        (true, true) => return Err("set either file or vars, not both".into()),
        (false, false) => return Err("set file (path to a dotenv file) or vars (KEY: value)".into()),
        (false, true) if source.optional => return Err("optional only applies to file sources".into()),
        _ => {}
    }
    for entry in source.vars.iter().flat_map(|vars| vars.0.iter()) {
        let Some((key, _)) = entry.split_once('=') else { return Err(format!("env entry {entry:?} must be KEY=VALUE")) };
        if !ENV_KEY.is_match(key) {
            return Err(format!("invalid env var name {key:?}"));
        }
    }
    Ok(())
}

fn check_check(check: &Check) -> Result<(), String> {
    let name = &check.name;
    if name.trim().is_empty() {
        return Err("check needs a name".into());
    }
    let url = check.url.as_deref().map(str::trim).filter(|url| !url.is_empty());
    let tcp = check.tcp.as_deref().map(str::trim).filter(|tcp| !tcp.is_empty());
    if url.is_some() == tcp.is_some() {
        return Err(format!("check {name:?}: set exactly one of url or tcp"));
    }
    let http_fields = check.method.is_some()
        || check.body.is_some()
        || !check.headers.is_empty()
        || check.expect_status.is_some()
        || check.expect_contains.is_some()
        || check.credential.is_some();
    if tcp.is_some() && http_fields {
        return Err(format!("check {name:?}: tcp checks only take tcp and timeout"));
    }
    if let Some(method) = check.method.as_deref().filter(|method| !method.is_empty())
        && !HTTP_METHODS.contains(&method.to_ascii_uppercase().as_str())
    {
        return Err(format!("check {name:?}: unsupported method {method:?}"));
    }
    if check.expect_status.is_some_and(|status| !(100..=599).contains(&status)) {
        return Err(format!("check {name:?}: expect_status must be 100-599"));
    }
    if let Some(url) = check.url.as_deref().filter(|_| url.is_some())
        && !["/", "http://", "https://", "${"].iter().any(|prefix| url.starts_with(prefix))
    {
        return Err(format!("check {name:?}: url must be a path (/health) or an absolute http(s) URL"));
    }
    Ok(())
}

fn check_checks(prefix: &str, checks: &[Check], out: &mut Vec<String>) {
    let mut seen = BTreeSet::new();
    for check in checks {
        if let Err(message) = check_check(check) {
            out.push(format!("{prefix}{message}"));
        }
        if !seen.insert(check.name.as_str()) {
            out.push(format!("{prefix}duplicate check name {:?}", check.name));
        }
    }
}

fn check_extensions(app: &App) -> Vec<String> {
    let mut out = Vec::new();
    for (index, source) in app.env_sources().iter().enumerate() {
        if let Err(message) = check_env_source(source) {
            out.push(format!("env_sources[{index}]: {message}"));
        }
    }
    check_checks("checks: ", app.checks(), &mut out);
    if let Some(default) = app.default_mode.as_deref().filter(|mode| !mode.is_empty())
        && !app.modes.is_empty()
        && !app.modes.contains_key(default)
    {
        out.push(format!("default_mode {default:?} is not one of the modes ({})", app.mode_names().join(", ")));
    }
    for (name, mode) in &app.modes {
        if !valid_name(name) {
            out.push(format!("modes.{name}: mode names use letters, digits, '.', '_' or '-'"));
        }
        for (index, source) in mode.env_sources.iter().flatten().enumerate() {
            if let Err(message) = check_env_source(source) {
                out.push(format!("modes.{name}.env_sources[{index}]: {message}"));
            }
        }
        for pattern in mode.readiness.iter().flatten() {
            if let Err(message) = check_pattern(pattern) {
                out.push(format!("modes.{name}.readiness: {message}"));
            }
        }
        if let Some(policy) = mode.restart.as_ref().and_then(|restart| restart.policy.as_deref())
            && !matches!(policy, "" | "never" | "on-failure" | "always")
        {
            out.push(format!("modes.{name}.restart: invalid policy {policy:?} (want never|on-failure|always)"));
        }
        if mode.health_check.as_ref().is_some_and(|health| health.http.is_some() && health.tcp.is_some()) {
            out.push(format!("modes.{name}.health_check: set only one of http or tcp"));
        }
        check_checks(&format!("modes.{name}.checks: "), mode.checks.as_deref().unwrap_or_default(), &mut out);
    }
    out
}

fn check_cycles(report: &mut Report<'_>, apps: &BTreeMap<String, App>) {
    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        Visiting,
        Done,
    }
    fn visit<'a>(
        name: &'a str,
        apps: &'a BTreeMap<String, App>,
        marks: &mut HashMap<&'a str, Mark>,
        stack: &mut Vec<&'a str>,
        found: &mut Vec<(String, String)>,
    ) {
        match marks.get(name) {
            Some(Mark::Done) => return,
            Some(Mark::Visiting) => {
                let mut cycle: Vec<&str> = stack.clone();
                cycle.push(name);
                found.push((name.to_owned(), cycle.join(" -> ")));
                return;
            }
            None => {}
        }
        marks.insert(name, Mark::Visiting);
        stack.push(name);
        for dependency in apps.get(name).map(App::depends_on).unwrap_or_default() {
            if let Some((key, _)) = apps.get_key_value(dependency) {
                visit(key, apps, marks, stack, found);
            }
        }
        stack.pop();
        marks.insert(name, Mark::Done);
    }
    let mut marks = HashMap::new();
    let mut found = Vec::new();
    for name in apps.keys() {
        visit(name, apps, &mut marks, &mut Vec::new(), &mut found);
    }
    for (name, cycle) in found {
        report.push(&["apps", &name], format!("apps.{name}.depends_on"), format!("depends_on cycle: {cycle}"));
    }
}
