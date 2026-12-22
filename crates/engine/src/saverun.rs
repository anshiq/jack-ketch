use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

use jk_config::{App, Check, EnvLayer, EnvSource, EnvVars, Mode, merge_env, valid_name};
use jk_proto::api::{CheckSpec, EnvSourceSpec, SaveRunRequest, SaveRunResult, SaveSuggestion};
use jk_proto::engine::GitignoreStatus;
use regex::Regex;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use toml_edit::{DocumentMut, Item, Table, value};

use crate::config_sync::{LAYER_PROJECT, LAYER_WORKSPACE, stored_text};
use crate::doc;
use crate::engine::{ApplyConfig, Engine, EngineError, Result};
use crate::settings::{add_to_list, string_list};
use crate::workspace::WorkspaceRuntime;

static SLUG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^a-z0-9_.-]+").expect("valid pattern"));

const SAVE_DENYLIST: [&str; 38] = [
    "sh",
    "bash",
    "zsh",
    "fish",
    "dash",
    "ksh",
    "csh",
    "tcsh",
    "pwsh",
    "powershell",
    "cmd",
    "env",
    "sudo",
    "doas",
    "nohup",
    "timeout",
    "docker",
    "podman",
    "kubectl",
    "helm",
    "git",
    "ls",
    "cat",
    "grep",
    "rg",
    "find",
    "echo",
    "curl",
    "wget",
    "sleep",
    "tail",
    "head",
    "true",
    "false",
    "ssh",
    "scp",
    "rsync",
    "tar",
];

const STAGE_KEYS: [&str; 12] = [
    "APP_ENV",
    "NODE_ENV",
    "RAILS_ENV",
    "RACK_ENV",
    "ENVIRONMENT",
    "ENV",
    "FLASK_ENV",
    "DJANGO_ENV",
    "SPRING_PROFILES_ACTIVE",
    "ASPNETCORE_ENVIRONMENT",
    "GO_ENV",
    "STAGE",
];

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RunOrigin {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub app: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub mode: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub workdir: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub env_file: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub shell: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub saved_app: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub saved_mode: String,
}

fn go_list(values: &[String]) -> Value {
    if values.is_empty() { Value::Null } else { json!(values) }
}

pub fn normalize_workdir(workspace: &Path, workdir: &str) -> String {
    if workdir.is_empty() || workdir == "." || workdir == "./" {
        return ".".into();
    }
    if workdir.starts_with('/') {
        let root = workspace.to_string_lossy();
        if !root.is_empty()
            && let Some(rest) = workdir.strip_prefix(root.as_ref())
        {
            let rest = rest.trim_start_matches('/');
            return if rest.is_empty() { ".".into() } else { rest.to_owned() };
        }
        return workdir.to_owned();
    }
    workdir.strip_prefix("./").unwrap_or(workdir).to_owned()
}

impl RunOrigin {
    pub fn parse(spec_json: &str) -> Self {
        serde_json::from_str(spec_json).unwrap_or_default()
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".into())
    }

    fn has_overrides(&self) -> bool {
        !self.env.is_empty() || !self.env_file.is_empty()
    }

    pub fn signature(&self, workspace: &Path) -> String {
        let mut env = self.env.clone();
        env.sort();
        let array =
            json!([self.app, self.mode, go_list(&self.command), normalize_workdir(workspace, &self.workdir), go_list(&env), self.env_file]);
        doc::sha256_hex(&array.to_string())[..24].to_owned()
    }
}

pub fn command_base(command: &str) -> String {
    let base = Path::new(command).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| command.to_owned());
    let base = base.strip_suffix(".exe").unwrap_or(&base);
    base.strip_suffix(".cmd").unwrap_or(base).to_owned()
}

pub fn saveable(origin: &RunOrigin) -> bool {
    if origin.shell || !origin.saved_app.is_empty() {
        return false;
    }
    if !origin.app.is_empty() {
        return origin.has_overrides();
    }
    origin.command.first().is_some_and(|command| !SAVE_DENYLIST.contains(&command_base(command).as_str()))
}

fn slug(text: &str) -> String {
    let lower = text.trim().to_lowercase();
    let replaced = SLUG.replace_all(&lower, "-");
    let mut out = replaced.trim_matches(|c| c == '-' || c == '.').to_owned();
    if out.len() > 40 {
        let mut cut = 40;
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out = out[..cut].trim_matches(|c| c == '-' || c == '.').to_owned();
    }
    out
}

fn env_value<'a>(env: &'a [String], key: &str) -> &'a str {
    env.iter().rev().find_map(|kv| kv.split_once('=').filter(|(k, _)| *k == key).map(|(_, v)| v)).unwrap_or("")
}

fn stage_from_env(env: &[String]) -> &'static str {
    for key in STAGE_KEYS {
        match env_value(env, key).to_lowercase().as_str() {
            "production" | "prod" => return "prod",
            "staging" | "stage" => return "staging",
            "test" | "testing" => return "test",
            "qa" => return "qa",
            "local" => return "local",
            _ => {}
        }
    }
    ""
}

fn has_arg(args: &[String], flags: &[&str]) -> bool {
    args.iter().any(|arg| flags.iter().any(|flag| arg == flag || arg.starts_with(&format!("{flag}="))))
}

pub fn derive_mode(command: &[String], env: &[String], task: bool) -> String {
    let Some((program, args)) = command.split_first() else { return "default".into() };
    let base = command_base(program);
    let first = || args.iter().find(|a| !a.starts_with('-')).cloned().unwrap_or_default();
    let mut mode = String::new();
    match base.as_str() {
        "npm" | "pnpm" | "yarn" | "bun" => {
            let sub = first();
            match sub.as_str() {
                "run" | "run-script" => {
                    if let Some(index) = args.iter().position(|a| a == "run" || a == "run-script")
                        && let Some(script) = args.get(index + 1)
                    {
                        mode = script.clone();
                    }
                }
                "start" | "test" | "dev" | "build" | "serve" => mode = sub,
                "install" | "i" | "ci" | "add" => mode = "install".into(),
                "" => {}
                _ if base != "npm" => mode = sub,
                _ => {}
            }
        }
        "npx" | "bunx" | "pnpx" | "dlx" => {
            let tool = first();
            mode = match tool.as_str() {
                "vite" | "nodemon" | "tsx" | "ts-node-dev" => {
                    if has_arg(args, &["build"]) {
                        "build".into()
                    } else if has_arg(args, &["preview"]) {
                        "preview".into()
                    } else {
                        "dev".into()
                    }
                }
                "next" | "nuxt" | "astro" | "remix" => args
                    .iter()
                    .skip(1)
                    .find(|a| ["start", "build", "dev", "preview"].contains(&a.as_str()))
                    .cloned()
                    .unwrap_or_else(|| "dev".into()),
                "jest" | "vitest" | "mocha" | "ava" => "test".into(),
                "playwright" | "cypress" => "e2e".into(),
                "tsc" => "typecheck".into(),
                "eslint" => "lint".into(),
                _ => tool,
            };
        }
        "node" | "deno" | "tsx" | "ts-node" | "nodemon" => {
            mode = if base == "deno" && first() == "test" { "test".into() } else { "dev".into() };
        }
        "go" => {
            mode = match first().as_str() {
                "run" => "dev".into(),
                "test" => "test".into(),
                "build" => "build".into(),
                "generate" => "generate".into(),
                other => other.to_owned(),
            };
        }
        "cargo" => match first().as_str() {
            "run" => mode = if has_arg(args, &["--release", "-r"]) { "release".into() } else { "dev".into() },
            sub @ ("test" | "build" | "bench" | "check") => mode = sub.to_owned(),
            "watch" => mode = "watch".into(),
            _ => {}
        },
        "python" | "python3" | "uv" | "poetry" | "pipenv" | "pdm" | "hatch" | "rye" => {
            let mut rest: &[String] = args;
            while let Some(head) = rest.first() {
                if ["run", "-m", "--", "-u"].contains(&head.as_str()) || command_base(head).starts_with("python") {
                    rest = &rest[1..];
                } else {
                    break;
                }
            }
            if let Some(tool) = rest.first().map(|t| command_base(t)) {
                let sub = rest.get(1).cloned().unwrap_or_default();
                mode = match tool.as_str() {
                    "manage.py" if sub == "runserver" || sub.is_empty() => "dev".into(),
                    "manage.py" => sub,
                    "pytest" | "unittest" | "tox" | "nox" => "test".into(),
                    "uvicorn" | "hypercorn" | "granian" => {
                        if has_arg(rest, &["--reload"]) {
                            "dev".into()
                        } else {
                            "serve".into()
                        }
                    }
                    "gunicorn" => "prod".into(),
                    "fastapi" if sub == "run" => "serve".into(),
                    "fastapi" | "flask" => "dev".into(),
                    "celery" => {
                        if has_arg(rest, &["beat"]) {
                            "beat".into()
                        } else {
                            "worker".into()
                        }
                    }
                    script if script.ends_with(".py") => script.trim_end_matches(".py").to_owned(),
                    other => other.to_owned(),
                };
            }
        }
        "pytest" | "jest" | "vitest" | "mocha" | "rspec" | "phpunit" => mode = "test".into(),
        "uvicorn" | "hypercorn" => mode = if has_arg(args, &["--reload"]) { "dev".into() } else { "serve".into() },
        "gunicorn" => mode = "prod".into(),
        "celery" => mode = "worker".into(),
        "make" | "just" | "task" | "mage" => {
            mode = first();
            if mode.is_empty() {
                mode = "default".into();
            }
        }
        "mvn" | "mvnw" | "gradle" | "gradlew" => {
            let joined = args.join(" ");
            if joined.contains("spring-boot:run") || joined.contains("bootRun") || joined.contains("quarkus:dev") {
                mode = "dev".into();
            } else if joined.contains("test") {
                mode = "test".into();
            } else if joined.contains("package") || joined.contains("build") || joined.contains("install") {
                mode = "build".into();
            }
        }
        "rails" => mode = if ["server", "s"].contains(&first().as_str()) { "dev".into() } else { first() },
        "dotnet" => mode = if ["run", "watch"].contains(&first().as_str()) { "dev".into() } else { first() },
        "flutter" => mode = if first() == "run" { "dev".into() } else { first() },
        "air" | "reflex" | "watchexec" | "entr" => mode = "watch".into(),
        _ => {}
    }
    let headless = env_value(env, "HEADLESS");
    if has_arg(args, &["--headless"]) || headless.eq_ignore_ascii_case("true") || headless == "1" {
        mode = if ["", "dev", "start", "default"].contains(&mode.as_str()) { "headless".into() } else { format!("{mode}-headless") };
    }
    if has_arg(args, &["--prod", "--production"]) && ["", "dev", "start"].contains(&mode.as_str()) {
        mode = "prod".into();
    }
    let stage = stage_from_env(env);
    if !stage.is_empty() && ["", "dev", "start", "serve", "default"].contains(&mode.as_str()) {
        mode = stage.into();
    }
    if task && (mode == "dev" || mode.is_empty()) {
        mode = "run".into();
    }
    let mode = slug(&mode);
    if mode.is_empty() || !valid_name(&mode) { "default".into() } else { mode }
}

fn mode_from_origin(command: &[String], env: &[String], env_file: &str) -> Mode {
    let mut sources = Vec::new();
    if !env_file.is_empty() {
        sources.push(EnvSource { file: Some(env_file.to_owned()), ..EnvSource::default() });
    }
    if !env.is_empty() {
        sources.push(EnvSource { vars: Some(EnvVars(env.to_vec())), ..EnvSource::default() });
    }
    Mode {
        command: Some(command.to_vec()).filter(|c| !c.is_empty()),
        env_sources: Some(sources).filter(|s| !s.is_empty()),
        ..Mode::default()
    }
}

fn app_workdir(app: &App) -> String {
    let workdir = if app.workdir().is_empty() { "." } else { app.workdir() };
    let trimmed = workdir.trim_end_matches('/');
    trimmed.strip_prefix("./").unwrap_or(trimmed).to_owned()
}

fn non_dot(a: &str, b: &str) -> String {
    [b, a].into_iter().find(|v| !v.is_empty() && *v != ".").unwrap_or("").to_owned()
}

#[derive(Clone, Debug, Default)]
struct Draft {
    app: String,
    mode: String,
    new_app: bool,
    mode_exists: bool,
    app_type: String,
    workdir: String,
    spec: Mode,
    append_only: bool,
}

fn existing_match(apps: &BTreeMap<String, App>, workspace: &Path, origin: &RunOrigin) -> Option<(String, String)> {
    if origin.command.is_empty() {
        return None;
    }
    let workdir = normalize_workdir(workspace, &origin.workdir);
    for (name, app) in apps {
        let candidates = std::iter::once(None).chain(app.mode_names().into_iter().map(Some));
        for candidate in candidates {
            let Ok(resolved) = app.resolve_mode(candidate) else { continue };
            if resolved.app.command() != origin.command.as_slice() || app_workdir(&resolved.app) != workdir {
                continue;
            }
            let mode = resolved.mode.clone().unwrap_or_default();
            if !origin.has_overrides() {
                return Some((name.clone(), mode));
            }
            let mut have: HashMap<&str, &str> = HashMap::new();
            let mut files: HashSet<&str> = HashSet::new();
            for link in &resolved.env_chain {
                if let Some(file) = link.source.file.as_deref() {
                    files.insert(file);
                }
                for (key, value) in link.source.vars.iter().flat_map(EnvVars::pairs) {
                    have.insert(key, value);
                }
            }
            let ok = (origin.env_file.is_empty() || files.contains(origin.env_file.as_str()))
                && origin.env.iter().all(|kv| kv.split_once('=').is_some_and(|(k, v)| have.get(k) == Some(&v)));
            if ok {
                return Some((name.clone(), mode));
            }
        }
    }
    None
}

fn draft(
    apps: &BTreeMap<String, App>,
    workspace: &Path,
    origin: &RunOrigin,
    profile: &str,
    task: bool,
    want_app: &str,
    want_mode: &str,
) -> Result<Draft> {
    let mut d =
        Draft { app_type: if profile.is_empty() || profile == "generic" { String::new() } else { profile.to_owned() }, ..Draft::default() };
    if !origin.app.is_empty() {
        let base = apps.get(&origin.app).ok_or_else(|| EngineError(format!("app {:?} is no longer in the config", origin.app)))?;
        d.app = if want_app.is_empty() || want_app == origin.app { origin.app.clone() } else { want_app.to_owned() };
        d.new_app = !apps.contains_key(&d.app);
        let source = if origin.mode.is_empty() { Mode::default() } else { base.modes.get(&origin.mode).cloned().unwrap_or_default() };
        let resolved = base.resolve_mode(Some(origin.mode.as_str()).filter(|m| !m.is_empty())).map_err(EngineError)?;
        d.mode = want_mode.to_owned();
        if d.mode.is_empty() && d.app == origin.app && !origin.has_overrides() {
            d.mode = origin.mode.clone();
        } else if d.mode.is_empty() {
            let stage = stage_from_env(&origin.env);
            d.mode = if !stage.is_empty() {
                stage.into()
            } else if !origin.mode.is_empty() {
                format!("{}-custom", origin.mode)
            } else {
                "custom".into()
            };
        }
        if !d.new_app && d.mode == origin.mode {
            d.append_only = true;
            d.spec = Mode { command: None, ..mode_from_origin(&[], &origin.env, &origin.env_file) };
            d.mode_exists = true;
            return Ok(d);
        }
        let mut spec = Mode { description: None, ..source };
        if spec.command.as_ref().is_none_or(Vec::is_empty) {
            spec.command = Some(resolved.app.command().to_vec());
        }
        if d.new_app {
            spec.workdir = Some(resolved.app.workdir().to_owned()).filter(|w| !w.is_empty());
            spec.env_sources =
                Some(resolved.env_chain.iter().map(|link| link.source.clone()).collect::<Vec<_>>()).filter(|s| !s.is_empty());
            spec.env_file = None;
            spec.env = None;
        }
        let extra = mode_from_origin(&[], &origin.env, &origin.env_file).env_sources.unwrap_or_default();
        let mut sources = spec.env_sources.take().unwrap_or_default();
        sources.extend(extra);
        spec.env_sources = Some(sources).filter(|s| !s.is_empty());
        d.spec = spec;
        if !d.new_app {
            d.mode_exists = base.modes.contains_key(&d.mode);
        }
        return Ok(d);
    }
    let workdir = normalize_workdir(workspace, &origin.workdir);
    d.workdir = workdir.clone();
    d.spec = mode_from_origin(&origin.command, &origin.env, &origin.env_file);
    if want_app.is_empty() {
        let same_dir: Vec<&String> = apps.iter().filter(|(_, app)| app_workdir(app) == workdir).map(|(name, _)| name).collect();
        let pick = same_dir
            .iter()
            .find(|name| !d.app_type.is_empty() && apps[name.as_str()].kind.as_deref() == Some(d.app_type.as_str()))
            .or_else(|| (same_dir.len() == 1).then(|| &same_dir[0]))
            .map(|name| (*name).clone());
        match pick {
            Some(name) => d.app = name,
            None => {
                d.new_app = true;
                let base = if workdir == "." { workspace.file_name() } else { Path::new(&workdir).file_name() };
                let mut name = slug(&base.map(|b| b.to_string_lossy().into_owned()).unwrap_or_default());
                if name.is_empty() || !valid_name(&name) {
                    name = "app".into();
                }
                let mut candidate = name.clone();
                let mut n = 2;
                while apps.contains_key(&candidate) {
                    candidate = format!("{name}-{n}");
                    n += 1;
                }
                d.app = candidate;
            }
        }
    } else {
        d.app = want_app.to_owned();
        match apps.get(want_app) {
            Some(existing) if app_workdir(existing) != workdir => d.spec.workdir = Some(workdir.clone()),
            Some(_) => {}
            None => d.new_app = true,
        }
    }
    d.mode = if want_mode.is_empty() { derive_mode(&origin.command, &origin.env, task) } else { want_mode.to_owned() };
    if !d.new_app
        && let Some(app) = apps.get(&d.app)
    {
        if app.modes.contains_key(&d.mode) && want_mode.is_empty() {
            let base = d.mode.clone();
            let mut n = 2;
            while app.modes.contains_key(&format!("{base}-{n}")) {
                n += 1;
            }
            d.mode = format!("{base}-{n}");
        }
        d.mode_exists = app.modes.contains_key(&d.mode);
    }
    Ok(d)
}

fn typed<T: DeserializeOwned>(item: &Item) -> std::result::Result<T, String> {
    let mut document = DocumentMut::new();
    document.insert("v", item.clone());
    #[derive(Deserialize)]
    struct Wrapper<T> {
        v: T,
    }
    toml::from_str::<Wrapper<T>>(&document.to_string()).map(|w| w.v).map_err(|err| err.to_string())
}

fn render_snippet(d: &Draft, checks: &[Check], description: &str) -> Result<String> {
    let mut spec = d.spec.clone();
    if !description.is_empty() {
        spec.description = Some(description.to_owned());
    }
    if !checks.is_empty() {
        spec.checks = Some(checks.to_vec());
    }
    let mut document = DocumentMut::new();
    let apps = doc::apps(&mut document);
    if d.mode.is_empty() {
        let app = App {
            description: spec.description.clone(),
            env_sources: spec.env_sources.clone(),
            checks: spec.checks.clone(),
            ..App::default()
        };
        apps.insert(&d.app, doc::to_item(&app)?);
        return Ok(doc::render(&document));
    }
    if d.new_app {
        let workdir = non_dot(&d.workdir, spec.workdir.as_deref().unwrap_or(""));
        let app = App {
            workdir: Some(workdir).filter(|w| !w.is_empty()),
            kind: Some(d.app_type.clone()).filter(|t| !t.is_empty()),
            default_mode: Some(d.mode.clone()),
            modes: BTreeMap::from([(d.mode.clone(), Mode { workdir: None, ..spec })]),
            ..App::default()
        };
        apps.insert(&d.app, doc::to_item(&app)?);
        return Ok(doc::render(&document));
    }
    let app = App { modes: BTreeMap::from([(d.mode.clone(), spec)]), ..App::default() };
    apps.insert(&d.app, doc::to_item(&app)?);
    Ok(doc::render(&document))
}

fn merge_sources(existing: &[EnvSource], add: &[EnvSource]) -> Vec<EnvSource> {
    let mut out = existing.to_vec();
    for source in add {
        if let Some(file) = &source.file {
            if !out.iter().any(|x| x.file.as_ref() == Some(file)) {
                out.push(source.clone());
            }
            continue;
        }
        if let Some(last) = out.last_mut()
            && let Some(vars) = &last.vars
        {
            let (merged, _) = merge_env(&[
                EnvLayer { name: String::new(), vars: vars.0.clone() },
                EnvLayer { name: String::new(), vars: source.vars.clone().unwrap_or_default().0 },
            ]);
            last.vars = Some(EnvVars(merged));
            continue;
        }
        out.push(source.clone());
    }
    out
}

fn merge_checks(base: &[Check], add: &[Check]) -> Vec<Check> {
    let mut out = base.to_vec();
    for check in add {
        match out.iter_mut().find(|c| c.name == check.name) {
            Some(existing) => *existing = check.clone(),
            None => out.push(check.clone()),
        }
    }
    out
}

fn checks_from_api(specs: &[CheckSpec]) -> Vec<Check> {
    specs
        .iter()
        .map(|spec| {
            let method = spec.method.to_uppercase();
            Check {
                name: spec.name.clone(),
                method: Some(method).filter(|m| !m.is_empty() && m != "GET"),
                url: Some(spec.url.clone()).filter(|u| !u.is_empty()),
                tcp: Some(spec.tcp.clone()).filter(|t| !t.is_empty()),
                headers: spec.headers.clone(),
                body: Some(spec.body.clone()).filter(|b| !b.is_empty()),
                expect_status: u16::try_from(spec.expect_status).ok().filter(|s| *s > 0),
                expect_contains: Some(spec.expect_contains.clone()).filter(|e| !e.is_empty()),
                timeout: (spec.timeout_ms > 0).then(|| jk_config::Duration(std::time::Duration::from_millis(spec.timeout_ms))),
                credential: Some(spec.credential.trim().to_owned()).filter(|c| !c.is_empty()),
            }
        })
        .collect()
}

fn set_string(table: &mut Table, key: &str, text: &str) {
    table.insert(key, value(text));
}

fn put_item<T: Serialize>(table: &mut Table, key: &str, data: &T) -> Result<()> {
    let item = doc::to_item(data)?;
    let item = match item {
        Item::Table(mut nested) if !nested.is_empty() && !key.is_empty() => {
            nested.decor_mut().set_prefix("\n");
            Item::Table(nested)
        }
        other => other,
    };
    table.insert(key, item);
    Ok(())
}

fn upsert_app_level(app: &mut Table, d: &Draft, checks: &[Check], request: &SaveRunRequest) -> Result<&'static str> {
    let current_sources: Vec<EnvSource> = app.get("env_sources").map(typed).transpose()?.unwrap_or_default();
    let current_checks: Vec<Check> = app.get("checks").map(typed).transpose()?.unwrap_or_default();
    let next_sources = merge_sources(&current_sources, d.spec.env_sources.as_deref().unwrap_or_default());
    let next_checks = merge_checks(&current_checks, checks);
    let mut changed = false;
    if next_sources != current_sources {
        put_item(app, "env_sources", &next_sources)?;
        changed = true;
    }
    if next_checks != current_checks {
        put_item(app, "checks", &next_checks)?;
        changed = true;
    }
    if !request.description.is_empty() && app.get("description").and_then(Item::as_str) != Some(request.description.as_str()) {
        set_string(app, "description", &request.description);
        changed = true;
    }
    Ok(if changed { "updated" } else { "unchanged" })
}

fn upsert_mode(current: &str, d: &Draft, checks: &[Check], request: &SaveRunRequest) -> Result<(String, &'static str)> {
    let mut document = doc::parse(current)?;
    let apps = doc::apps(&mut document);
    let created = !apps.contains_key(&d.app);
    if created {
        let mut table = Table::new();
        table.decor_mut().set_prefix("\n");
        if d.new_app {
            let workdir = non_dot(&d.workdir, d.spec.workdir.as_deref().unwrap_or(""));
            if !workdir.is_empty() {
                set_string(&mut table, "workdir", &workdir);
            }
            if !d.app_type.is_empty() {
                set_string(&mut table, "type", &d.app_type);
            }
        }
        apps.insert(&d.app, Item::Table(table));
    }
    let app = apps.get_mut(&d.app).and_then(Item::as_table_mut).ok_or_else(|| EngineError(format!("apps.{} is not a table", d.app)))?;
    if d.mode.is_empty() {
        if !d.append_only {
            return Err("invalid_argument: a mode name is required".into());
        }
        let outcome = upsert_app_level(app, d, checks, request)?;
        return Ok((doc::render(&document), outcome));
    }
    let mut spec = d.spec.clone();
    if d.new_app {
        spec.workdir = None;
    }
    let has_default = app.contains_key("default_mode");
    let has_command = app.contains_key("command");
    let modes = doc::ensure_table(app, "modes");
    let outcome;
    if let Some(item) = modes.get(&d.mode) {
        let existing: Mode = typed(item)?;
        let mut next = existing.clone();
        if d.append_only {
            next.env_sources =
                Some(merge_sources(existing.env_sources.as_deref().unwrap_or_default(), spec.env_sources.as_deref().unwrap_or_default()))
                    .filter(|s| !s.is_empty());
        } else {
            let candidate = Mode { description: existing.description.clone(), checks: existing.checks.clone(), ..spec.clone() };
            if candidate != existing {
                if !request.overwrite {
                    return Err(format!(
                        "invalid_argument: app {:?} already has a mode {:?} with different settings; pick another mode name or pass overwrite=true",
                        d.app, d.mode
                    )
                    .into());
                }
                next = candidate;
            }
        }
        if !request.description.is_empty() {
            next.description = Some(request.description.clone());
        }
        next.checks = Some(merge_checks(next.checks.as_deref().unwrap_or_default(), checks)).filter(|c| !c.is_empty());
        if next == existing {
            return Ok((String::new(), "unchanged"));
        }
        put_item(modes, &d.mode, &next)?;
        outcome = if d.append_only { "updated" } else { "replaced" };
    } else {
        if d.append_only {
            spec.command = None;
        }
        if !request.description.is_empty() {
            spec.description = Some(request.description.clone());
        }
        spec.checks = Some(merge_checks(spec.checks.as_deref().unwrap_or_default(), checks)).filter(|c| !c.is_empty());
        put_item(modes, &d.mode, &spec)?;
        outcome = "added";
    }
    let only_mode = modes.len() == 1;
    if request.set_default || (created && d.new_app) || (!has_default && !has_command && only_mode && created) {
        set_string(app, "default_mode", &d.mode);
    }
    Ok((doc::render(&document), outcome))
}

fn start_with(app: &str, mode: &str) -> String {
    if mode.is_empty() { format!("start_process(app={app:?})") } else { format!("start_process(app={app:?}, mode={mode:?})") }
}

fn dismiss_key(project_id: &str) -> String {
    format!("save_dismissed:{project_id}")
}

fn apps_of(workspace: &WorkspaceRuntime) -> BTreeMap<String, App> {
    workspace.resolved().map(|r| r.apps).unwrap_or_default()
}

impl Engine {
    pub async fn save_suggestion(&self, workspace_id: &str, process_id: &str) -> Result<Option<SaveSuggestion>> {
        if !self.suggest_saving() {
            return Ok(None);
        }
        let (workspace, runtime) = self.runtime_for(workspace_id).await?;
        let Some(row) = self.store().process(process_id).ok().flatten() else { return Ok(None) };
        let origin = RunOrigin::parse(&row.spec_json);
        if !saveable(&origin) {
            return Ok(None);
        }
        let Ok(outcome) = runtime.outcome(process_id) else { return Ok(None) };
        if !outcome.success {
            return Ok(None);
        }
        let signature = origin.signature(workspace.path());
        if string_list(self.store(), &dismiss_key(workspace.project_id())).contains(&signature) {
            return Ok(None);
        }
        let apps = apps_of(&workspace);
        if existing_match(&apps, workspace.path(), &origin).is_some() {
            return Ok(None);
        }
        let Ok(d) = draft(&apps, workspace.path(), &origin, &outcome.profile, outcome.kind == "task", "", "") else { return Ok(None) };
        let what = match outcome.reason.as_str() {
            "ready" => "The process started and reported ready",
            "stable" => "The process has been running without errors",
            "exit_0" => "The command finished successfully",
            "ran_until_stopped" => "The process ran fine until it was stopped",
            _ => "This run",
        };
        let target =
            if d.new_app { format!("a new app {:?} with mode {:?}", d.app, d.mode) } else { format!("app {:?}, mode {:?}", d.app, d.mode) };
        Ok(Some(SaveSuggestion {
            process_id: process_id.to_owned(),
            kind: outcome.kind.clone(),
            reason: outcome.reason.clone(),
            app: d.app.clone(),
            mode: d.mode.clone(),
            new_app: d.new_app,
            mode_exists: d.mode_exists,
            app_type: d.app_type.clone(),
            command: d.spec.command.clone().unwrap_or_default(),
            workdir: d.workdir.clone(),
            env_sources: d
                .spec
                .env_sources
                .iter()
                .flatten()
                .map(|s| EnvSourceSpec {
                    file: s.file.clone().unwrap_or_default(),
                    optional: s.optional,
                    vars: s.vars.clone().unwrap_or_default().0,
                })
                .collect(),
            toml: render_snippet(&d, &[], "")?,
            ask: format!(
                "{what}. Save this setup (command, workdir, env) as {target} so it can be started again with start_process(app={:?}, mode={:?})? You can rename the app or mode, keep it only for this checkout, or say no.",
                d.app, d.mode
            ),
            next: format!(
                "Ask the user the question in ask (show toml). Yes: save_run_config(process_id={process_id:?}, app={:?}, mode={:?}) with any names they prefer (scope=\"workspace\" to keep it to this checkout). No: save_run_config(process_id={process_id:?}, action=\"dismiss\") so it is not suggested again.",
                d.app, d.mode
            ),
        }))
    }

    pub fn dismiss_save(&self, workspace_id: &str, process_id: &str) -> Result<()> {
        let workspace = self.workspace(workspace_id)?;
        let row = self.store().process(process_id).ok().flatten().ok_or_else(|| EngineError(format!("unknown process {process_id:?}")))?;
        add_to_list(self.store(), &dismiss_key(workspace.project_id()), &RunOrigin::parse(&row.spec_json).signature(workspace.path()))
            .map_err(EngineError)
    }

    pub async fn save_run(&self, workspace_id: &str, request: &SaveRunRequest, session_id: Option<&str>) -> Result<SaveRunResult> {
        if request.action == "dismiss" {
            self.dismiss_save(workspace_id, &request.process_id)?;
            return Ok(SaveRunResult {
                dismissed: true,
                message: "Not saved; this run will not be suggested again.".into(),
                ..SaveRunResult::default()
            });
        }
        if !request.action.is_empty() && request.action != "save" {
            return Err("invalid_argument: action must be save or dismiss".into());
        }
        let (workspace, runtime) = self.runtime_for(workspace_id).await?;
        let row = self
            .store()
            .process(&request.process_id)
            .ok()
            .flatten()
            .ok_or_else(|| EngineError(format!("unknown process {:?}", request.process_id)))?;
        if row.workspace_id != workspace_id {
            return Err(format!("invalid_argument: process {} belongs to another workspace", request.process_id).into());
        }
        let mut origin = RunOrigin::parse(&row.spec_json);
        if origin.shell {
            return Err("invalid_argument: shells opened with open_shell cannot be saved as apps".into());
        }
        if origin.app.is_empty() && origin.command.is_empty() {
            return Err(format!("invalid_argument: process {} has no recorded start command", request.process_id).into());
        }
        if !request.app.is_empty() && !valid_name(&request.app) {
            return Err(format!("invalid_argument: app name {:?}: use letters, digits, '.', '_' or '-'", request.app).into());
        }
        if !request.mode.is_empty() && !valid_name(&request.mode) {
            return Err(format!("invalid_argument: mode name {:?}: use letters, digits, '.', '_' or '-'", request.mode).into());
        }
        let scope = if request.scope.is_empty() { LAYER_PROJECT } else { request.scope.as_str() };
        if scope != LAYER_PROJECT && scope != LAYER_WORKSPACE {
            return Err("invalid_argument: scope must be project or workspace".into());
        }
        let (profile, task) = runtime.outcome(&request.process_id).map(|o| (o.profile, o.kind == "task")).unwrap_or_default();
        let mut d = draft(&apps_of(&workspace), workspace.path(), &origin, &profile, task, &request.app, &request.mode)?;
        if !request.env_sources.is_empty() {
            d.spec.env_sources = Some(
                request
                    .env_sources
                    .iter()
                    .map(|s| EnvSource {
                        file: Some(s.file.clone()).filter(|f| !f.is_empty()),
                        optional: s.optional,
                        vars: (!s.vars.is_empty()).then(|| EnvVars(s.vars.clone())),
                    })
                    .collect(),
            );
        }
        let checks = checks_from_api(&request.checks);
        let layer_workspace = if scope == LAYER_WORKSPACE { workspace_id } else { "" };
        let current = stored_text(self.store(), workspace.project_id(), scope, layer_workspace);
        let (text, outcome) = upsert_mode(&current, &d, &checks, request)?;
        let mut result = SaveRunResult {
            app: d.app.clone(),
            mode: d.mode.clone(),
            scope: scope.to_owned(),
            new_app: d.new_app,
            start_with: start_with(&d.app, &d.mode),
            toml: render_snippet(&d, &checks, &request.description)?,
            ..SaveRunResult::default()
        };
        if outcome == "unchanged" {
            result.saved = true;
            result.unchanged = true;
            result.message = "Already saved with the same settings.".into();
        } else {
            if let Some(error) = jk_config::validate(&text).into_iter().next() {
                return Err(format!("invalid_argument: saving would produce an invalid config: {error}").into());
            }
            let message = format!("save {} mode {} from {}", d.app, d.mode, request.process_id);
            let (revision, _) = self
                .apply_config(&ApplyConfig {
                    project_id: workspace.project_id(),
                    layer: scope,
                    workspace_id: layer_workspace,
                    text: &text,
                    source: "saved",
                    session_id,
                    message: &message,
                    restart_affected: false,
                })
                .await?;
            result.saved = true;
            result.revision = revision;
            result.replaced = outcome == "replaced";
            result.message = format!("Saved. Next time: {}.", result.start_with);
        }
        origin.saved_app = d.app.clone();
        origin.saved_mode = d.mode.clone();
        let _ = self.store().update_process_origin(&request.process_id, Some(&d.app), &origin.to_json());
        Ok(result)
    }

    pub fn gitignore_status(&self, workspace_id: &str) -> Result<GitignoreStatus> {
        let workspace = self.workspace(workspace_id)?;
        let _ = crate::config_sync::ensure_config(self.store(), workspace.project_id(), workspace.path());
        let mut files = Vec::new();
        for app in apps_of(&workspace).values() {
            let candidates = std::iter::once(None).chain(app.mode_names().into_iter().map(Some));
            for mode in candidates {
                let Ok(resolved) = app.resolve_mode(mode) else { continue };
                files.extend(resolved.env_chain.iter().filter_map(|link| link.source.file.clone()));
            }
        }
        let dismissed = string_list(self.store(), &format!("gitignore_dismissed:{}", workspace.project_id()));
        Ok(crate::gitignore::check(workspace.path(), &files, &dismissed))
    }

    pub fn update_gitignore(&self, workspace_id: &str, entries: &[String], dismiss: bool) -> Result<Value> {
        let workspace = self.workspace(workspace_id)?;
        let status = self.gitignore_status(workspace_id)?;
        if !status.repo {
            return Err(format!("invalid_argument: {} is not inside a git repository", workspace.path().display()).into());
        }
        let entries: Vec<String> =
            if entries.is_empty() { status.missing.iter().map(|m| m.path.clone()).collect() } else { entries.to_vec() };
        if dismiss {
            for entry in &entries {
                add_to_list(self.store(), &format!("gitignore_dismissed:{}", workspace.project_id()), entry).map_err(EngineError)?;
            }
            return Ok(json!({"dismissed": entries}));
        }
        let added = crate::gitignore::append(Path::new(&status.repo_root), &entries).map_err(|err| EngineError(err.to_string()))?;
        let after = self.gitignore_status(workspace_id)?;
        let mut out = json!({"added": added, "gitignore": status.gitignore, "status": after});
        if !after.tracked.is_empty() {
            out["hint"] = json!(format!(
                "These files are already committed; ignoring them does not untrack them. If the user wants, run: git rm --cached -r {}",
                after.tracked.join(" ")
            ));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|p| (*p).to_owned()).collect()
    }

    #[test]
    fn modes_are_derived_like_go() {
        let cases: [(&[&str], &[&str], bool, &str); 16] = [
            (&["npm", "run", "dev"], &[], false, "dev"),
            (&["pnpm", "storybook"], &[], false, "storybook"),
            (&["npx", "vite", "build"], &[], false, "build"),
            (&["npx", "next", "start"], &[], false, "start"),
            (&["go", "run", "./cmd/api"], &[], false, "dev"),
            (&["go", "run", "./cmd/api"], &[], true, "run"),
            (&["cargo", "run", "--release"], &[], false, "release"),
            (&["uv", "run", "uvicorn", "main:app", "--reload"], &[], false, "dev"),
            (&["python", "manage.py", "migrate"], &[], false, "migrate"),
            (&["python3", "scripts/seed.py"], &[], false, "seed"),
            (&["make"], &[], false, "default"),
            (&["./gradlew", "bootRun"], &[], false, "dev"),
            (&["npm", "start"], &["NODE_ENV=production"], false, "prod"),
            (&["node", "server.js"], &["HEADLESS=1"], false, "headless"),
            (&["npm", "test", "--headless"], &[], false, "test-headless"),
            (&["weird-tool", "x"], &[], false, "default"),
        ];
        for (command, env, task, want) in cases {
            assert_eq!(derive_mode(&cmd(command), &cmd(env), task), want, "{command:?}");
        }
        assert_eq!(slug("  My App!! / v2 "), "my-app-v2");
    }

    #[test]
    fn signatures_and_saveability() {
        let origin =
            RunOrigin { command: cmd(&["npm", "run", "dev"]), workdir: "/w/web".into(), env: cmd(&["B=2", "A=1"]), ..RunOrigin::default() };
        assert_eq!(
            origin.signature(Path::new("/w")),
            RunOrigin { workdir: "web".into(), env: cmd(&["A=1", "B=2"]), ..origin.clone() }.signature(Path::new("/w"))
        );
        assert_eq!(origin.signature(Path::new("/w")).len(), 24);
        assert!(saveable(&origin));
        assert!(!saveable(&RunOrigin { command: cmd(&["bash", "-c", "x"]), ..RunOrigin::default() }));
        assert!(!saveable(&RunOrigin { app: "api".into(), ..RunOrigin::default() }));
        assert!(saveable(&RunOrigin { app: "api".into(), env: cmd(&["X=1"]), ..RunOrigin::default() }));
        assert_eq!(RunOrigin::parse(r#"{"app":"api","envFile":".env","savedApp":"x"}"#).env_file, ".env");
        assert_eq!(normalize_workdir(Path::new("/w"), "/w"), ".");
        assert_eq!(normalize_workdir(Path::new("/w"), "./api"), "api");
    }

    #[test]
    fn saving_a_command_creates_an_app_with_a_default_mode() {
        let apps = BTreeMap::new();
        let origin =
            RunOrigin { command: cmd(&["npm", "run", "dev"]), workdir: "/w/web".into(), env: cmd(&["PORT=4000"]), ..RunOrigin::default() };
        let d = draft(&apps, Path::new("/w"), &origin, "nextjs", false, "", "").expect("draft");
        assert_eq!((d.app.as_str(), d.mode.as_str(), d.new_app, d.app_type.as_str()), ("web", "dev", true, "nextjs"));
        let (text, outcome) = upsert_mode("# mine\n[apps.api]\ncommand = [\"x\"]\n", &d, &[], &SaveRunRequest::default()).expect("upsert");
        assert_eq!(outcome, "added");
        let parsed = jk_config::parse(&text).expect("valid");
        let web = &parsed.apps["web"];
        assert_eq!((web.workdir(), web.kind.as_deref(), web.default_mode.as_deref()), ("web", Some("nextjs"), Some("dev")));
        assert_eq!(web.modes["dev"].command.as_deref(), Some(cmd(&["npm", "run", "dev"]).as_slice()));
        assert_eq!(web.modes["dev"].env_sources.as_ref().expect("sources")[0].vars, Some(EnvVars(cmd(&["PORT=4000"]))));
        assert!(text.starts_with("# mine\n[apps.api]"), "{text}");
        let again = draft(&parsed.apps, Path::new("/w"), &origin, "nextjs", false, "", "").expect("again");
        assert_eq!((again.app.as_str(), again.mode.as_str(), again.new_app), ("web", "dev-2", false));
        let snippet = render_snippet(&d, &[], "").expect("snippet");
        assert!(snippet.contains("[apps.web.modes.dev]") && snippet.contains("default_mode = \"dev\""), "{snippet}");
        let conflict = Draft {
            mode: "dev".into(),
            new_app: false,
            spec: mode_from_origin(&cmd(&["npm", "start"]), &[], ""),
            app: "web".into(),
            ..Draft::default()
        };
        assert!(upsert_mode(&text, &conflict, &[], &SaveRunRequest::default()).is_err());
        let (_, replaced) =
            upsert_mode(&text, &conflict, &[], &SaveRunRequest { overwrite: true, ..SaveRunRequest::default() }).expect("overwrite");
        assert_eq!(replaced, "replaced");
        assert_eq!(existing_match(&parsed.apps, Path::new("/w"), &origin), Some(("web".into(), "dev".into())));
    }

    #[test]
    fn overrides_on_an_app_append_env_to_the_same_mode() {
        let config = jk_config::parse("[apps.api]\ncommand = [\"npm\", \"start\"]\n[apps.api.modes.dev]\ncommand = [\"npm\", \"run\", \"dev\"]\nenv_sources = [{ vars = { A = \"1\" } }]\n").expect("config");
        let origin = RunOrigin { app: "api".into(), mode: "dev".into(), env: cmd(&["B=2"]), ..RunOrigin::default() };
        let d = draft(&config.apps, Path::new("/w"), &origin, "", false, "", "dev").expect("draft");
        assert!(d.append_only && d.mode_exists);
        let checks =
            checks_from_api(&[CheckSpec { name: "health".into(), url: "/health".into(), method: "get".into(), ..CheckSpec::default() }]);
        let current = jk_config::to_toml(&config);
        let (text, outcome) = upsert_mode(&current, &d, &checks, &SaveRunRequest::default()).expect("upsert");
        assert_eq!(outcome, "updated");
        let dev = jk_config::parse(&text).expect("valid").apps["api"].modes["dev"].clone();
        assert_eq!(dev.env_sources.expect("sources")[0].vars, Some(EnvVars(cmd(&["A=1", "B=2"]))));
        assert_eq!(dev.checks.expect("checks")[0].method, None);
        assert_eq!(dev.command.as_deref(), Some(cmd(&["npm", "run", "dev"]).as_slice()));
    }
}
