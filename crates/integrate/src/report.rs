use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

use crate::entry::{Node, cli_add, deeplink, entry};
use crate::harness::{Dialect, Format, Harness, SERVER_NAME, Scope, harnesses, lookup};
use crate::install::{Options, candidates, instruction_path, key_path, read, server_spec, target_for, target_paths, upsert};
use crate::paths::PathEnv;
use crate::{command, instructions, jsonc, toml};

#[derive(Clone, Debug, Default, Serialize)]
pub struct Detection {
    pub detected: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub version: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryStatus {
    pub path: String,
    pub file_exists: bool,
    pub installed: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub command: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    pub command_found: bool,
    pub up_to_date: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopeReport {
    pub scope: Scope,
    pub status: String,
    pub portable: bool,
    #[serde(skip_serializing_if = "str::is_empty")]
    pub note: &'static str,
    pub entries: Vec<EntryStatus>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstructionReport {
    pub path: String,
    pub file_exists: bool,
    pub installed: bool,
    pub up_to_date: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessReport {
    pub id: &'static str,
    pub display_name: &'static str,
    pub tier: u8,
    pub docs_url: &'static str,
    pub detection: Detection,
    pub scopes: Vec<ScopeReport>,
    #[serde(rename = "skillsSupported")]
    pub skills_supported: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<InstructionReport>,
    #[serde(skip_serializing_if = "str::is_empty")]
    pub manual_steps: &'static str,
    #[serde(skip_serializing_if = "str::is_empty")]
    pub restart_hint: &'static str,
    pub max_wait_ms: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Snippet {
    pub harness: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<Scope>,
    pub format: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub path: String,
    pub text: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub cli: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub deeplink: String,
    #[serde(skip_serializing_if = "str::is_empty")]
    pub steps: &'static str,
}

#[derive(Clone, Debug, Serialize)]
pub struct VerifyCheck {
    pub name: String,
    pub ok: bool,
    pub detail: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub path: String,
}

fn version_of(binary: &Path) -> String {
    let Ok(mut child) = Command::new(binary)
        .arg("--version")
        .env("NO_COLOR", "1")
        .env("CI", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return String::new();
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return String::new();
            }
        }
    }
    let mut text = String::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = std::io::Read::read_to_string(&mut out, &mut text);
    }
    let pattern = regex::Regex::new(r"\d+\.\d+(?:\.\d+)?(?:[-+][0-9A-Za-z.]+)?").ok();
    pattern.and_then(|re| re.find(&text).map(|m| m.as_str().to_owned())).unwrap_or_default()
}

fn which(binary: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(binary)).find(|c| c.is_file())
}

pub fn detect(harness: &Harness) -> Detection {
    let env = PathEnv::current("");
    let mut out = Detection::default();
    for binary in &harness.binaries {
        if let Some(path) = which(binary) {
            out.detected = true;
            out.evidence.push(format!("binary {}", path.display()));
            if out.version.is_empty() {
                out.version = version_of(&path);
            }
        }
    }
    for spec in &harness.detect_paths {
        let template = spec.template();
        if template.is_empty() {
            continue;
        }
        let path = env.expand(template);
        if path.exists() {
            out.detected = true;
            out.evidence.push(format!("path {}", path.display()));
        }
    }
    out
}

fn string_list(value: &Value) -> Vec<String> {
    value.as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default()
}

fn entry_from(value: &Value) -> (String, Vec<String>) {
    match &value["command"] {
        Value::String(command) => (command.clone(), string_list(&value["args"])),
        Value::Array(_) => {
            let parts = string_list(&value["command"]);
            parts.split_first().map(|(c, rest)| (c.clone(), rest.to_vec())).unwrap_or_default()
        }
        _ => (value["cmd"].as_str().unwrap_or_default().to_owned(), string_list(&value["args"])),
    }
}

fn read_entry(format: Format, data: &str, keys: &[String]) -> Result<Option<(String, Vec<String>)>, String> {
    match format {
        Format::Json | Format::Jsonc => Ok(jsonc::Doc::parse(data)?.get(keys, SERVER_NAME)?.map(|v| entry_from(&v))),
        Format::Toml => {
            let (_, ours) = toml::strip(data)?;
            Ok((!ours.is_empty()).then(|| toml::entry(&ours)))
        }
    }
}

fn problems(command: &str, args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    if Path::new(command).file_stem().is_some_and(|s| s == "jackketchd") {
        out.push("points to jackketchd (written by an older web UI); reinstall".into());
    }
    if args.first().map(String::as_str) != Some("serve") {
        out.push("arguments do not start with serve".into());
    }
    if !command::found(command) {
        out.push(format!("command not found: {command}"));
    }
    out
}

pub fn inspect(id: &str, scope: Scope, options: &Options) -> Result<Vec<EntryStatus>, String> {
    let resolved = target_for(id, scope, options)?;
    let env = PathEnv::current(&resolved.project);
    let paths = target_paths(&resolved.target, &env, true)?;
    let spec = server_spec(&resolved.harness, &resolved.target, options);
    let keys = key_path(&resolved.target, &resolved.project);
    let mut out = Vec::with_capacity(paths.len());
    for path in paths {
        let mut status = EntryStatus { path: path.display().to_string(), ..EntryStatus::default() };
        match read(&path) {
            Err(err) => status.problems.push(err),
            Ok(None) => {}
            Ok(Some(data)) => {
                status.file_exists = true;
                match read_entry(resolved.target.format, &data, &keys) {
                    Err(err) => status.problems.push(err),
                    Ok(None) => {}
                    Ok(Some((command, args))) => {
                        status.installed = true;
                        status.command_found = command::found(&command);
                        status.problems.extend(problems(&command, &args));
                        status.command = command;
                        status.args = args;
                        if let Ok(spec) = &spec
                            && let Ok(desired) = upsert(&resolved.harness, &resolved.target, &data, &keys, spec)
                        {
                            status.up_to_date = desired == data;
                        }
                    }
                }
            }
        }
        out.push(status);
    }
    Ok(out)
}

fn scope_status(entries: &[EntryStatus]) -> &'static str {
    let installed = entries.iter().filter(|e| e.installed).count();
    let broken = entries.iter().filter(|e| e.installed && !e.problems.is_empty()).count();
    let stale = entries.iter().filter(|e| e.installed && e.problems.is_empty() && !e.up_to_date).count();
    match () {
        () if installed == 0 => "absent",
        () if broken > 0 => "broken",
        () if stale > 0 || installed < entries.len() => "outdated",
        () => "installed",
    }
}

pub fn instruction_status(harness: &Harness, env: &PathEnv) -> Option<InstructionReport> {
    let path = instruction_path(harness, env)?;
    let mut out = InstructionReport { path: path.display().to_string(), file_exists: false, installed: false, up_to_date: false };
    if let Ok(Some(text)) = read(&path) {
        out.file_exists = true;
        if let Some(current) = instructions::up_to_date(&text) {
            out.installed = true;
            out.up_to_date = current;
        }
    }
    Some(out)
}

pub fn report(harness: &Harness, project: &str) -> HarnessReport {
    let mut scopes = Vec::new();
    for scope in harness.scope_list() {
        let target = harness.target(scope).cloned();
        let (portable, note) = target.as_ref().map_or((false, ""), |t| (t.portable, t.note));
        let mut item = ScopeReport { scope, status: String::new(), portable, note, entries: Vec::new(), error: String::new() };
        if scope != Scope::User && project.is_empty() {
            item.status = "unavailable".into();
            item.error = "select a project to manage this scope".into();
        } else {
            match inspect(harness.id, scope, &Options { project_dir: project.into(), command: String::new() }) {
                Ok(entries) => {
                    item.status = scope_status(&entries).into();
                    item.entries = entries;
                }
                Err(err) => {
                    item.status = "unavailable".into();
                    item.error = err;
                }
            }
        }
        scopes.push(item);
    }
    HarnessReport {
        id: harness.id,
        display_name: harness.display_name,
        tier: harness.tier,
        docs_url: harness.docs_url,
        detection: detect(harness),
        scopes,
        skills_supported: false,
        instructions: instruction_status(harness, &PathEnv::current(project)),
        manual_steps: harness.manual_steps,
        restart_hint: harness.restart_hint,
        max_wait_ms: harness.installed_max_wait_ms,
    }
}

pub fn report_all(project: &str) -> Vec<HarnessReport> {
    std::thread::scope(|scope| {
        let tasks: Vec<_> = harnesses().into_iter().map(|h| scope.spawn(move || report(&h, project))).collect();
        tasks.into_iter().filter_map(|t| t.join().ok()).collect()
    })
}

pub fn snippet(id: &str, scope: Scope, options: &Options) -> Result<Snippet, String> {
    let harness = lookup(id).ok_or_else(|| format!("unknown agent {id:?}"))?;
    if harness.tier != 1 {
        let command = if options.command.is_empty() { command::resolve(false)? } else { options.command.clone() };
        let spec = crate::entry::ServerSpec {
            command,
            args: vec!["serve".into(), "--harness".into(), harness.id.into()],
            env: Default::default(),
        };
        let node = Node::Object(vec![("mcpServers".into(), Node::Object(vec![(SERVER_NAME.into(), entry(Dialect::Plain, &spec))]))]);
        return Ok(Snippet {
            harness: harness.id.into(),
            scope: None,
            format: "json".into(),
            path: String::new(),
            text: format!("{}\n", node.pretty("", "  ")),
            cli: cli_add(&harness, &spec).unwrap_or_default(),
            deeplink: String::new(),
            steps: harness.manual_steps,
        });
    }
    let resolved = target_for(id, scope, options)?;
    let spec = server_spec(&resolved.harness, &resolved.target, options)?;
    let text = upsert(&resolved.harness, &resolved.target, "", &key_path(&resolved.target, &resolved.project), &spec)?;
    let path =
        candidates(&resolved.target, &PathEnv::current(&resolved.project)).first().map(|p| p.display().to_string()).unwrap_or_default();
    let user = scope == Scope::User;
    Ok(Snippet {
        harness: harness.id.into(),
        scope: Some(scope),
        format: resolved.target.format.as_str().into(),
        path,
        text,
        cli: if user { cli_add(&harness, &spec).unwrap_or_default() } else { String::new() },
        deeplink: if user { deeplink(&harness, &spec).unwrap_or_default() } else { String::new() },
        steps: harness.manual_steps,
    })
}

fn handshake(command: &str, args: &[String]) -> (bool, String) {
    let child = Command::new(command).args(args).arg("--check").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(err) => return (false, err.to_string()),
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while matches!(child.try_wait(), Ok(None)) {
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return (false, "no answer within 20s".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut text = String::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = std::io::Read::read_to_string(&mut out, &mut text);
    }
    let line = text.lines().rev().map(str::trim).find(|l| l.starts_with('{'));
    let Some(parsed) = line.and_then(|l| serde_json::from_str::<Value>(l).ok()) else { return (false, text.trim().to_owned()) };
    if parsed["ok"] == Value::Bool(true) {
        (
            true,
            format!(
                "{} tools, daemon {}",
                parsed["tools"].as_u64().unwrap_or_default(),
                parsed["daemonVersion"].as_str().unwrap_or_default()
            ),
        )
    } else {
        (false, parsed["error"].as_str().unwrap_or_default().to_owned())
    }
}

pub fn verify(id: &str, scope: Scope, options: &Options) -> Result<Vec<VerifyCheck>, String> {
    let mut checks = Vec::new();
    for entry in inspect(id, scope, options)? {
        let path = entry.path.clone();
        let detail = if entry.installed { "jack-ketch entry present" } else { "jack-ketch entry missing" };
        checks.push(VerifyCheck { name: "config".into(), ok: entry.installed, detail: detail.into(), path: path.clone() });
        if !entry.installed {
            continue;
        }
        checks.push(VerifyCheck { name: "command".into(), ok: entry.command_found, detail: entry.command.clone(), path: path.clone() });
        if !entry.problems.is_empty() {
            checks.push(VerifyCheck { name: "entry".into(), ok: false, detail: entry.problems.join("; "), path: path.clone() });
        }
        if !entry.command_found {
            continue;
        }
        let (ok, detail) = handshake(&entry.command, &entry.args);
        checks.push(VerifyCheck { name: "handshake".into(), ok, detail, path });
    }
    Ok(checks)
}
