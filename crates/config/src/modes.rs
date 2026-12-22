use std::sync::LazyLock;

use regex::Regex;

use crate::EnvVars;
use crate::model::{App, Check, EnvSource};

static PORT_TEMPLATE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\$\{port:([A-Za-z0-9_.-]+)\}").unwrap_or_else(|err| panic!("port template pattern: {err}")));

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LabeledEnvSource {
    pub label: String,
    pub source: EnvSource,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedApp {
    pub app: App,
    pub mode: Option<String>,
    pub env_chain: Vec<LabeledEnvSource>,
}

fn chain(prefix: &str, env_file: Option<&str>, env: Option<&EnvVars>, sources: &[EnvSource]) -> Vec<LabeledEnvSource> {
    let mut out = Vec::new();
    if let Some(file) = env_file.filter(|file| !file.is_empty()) {
        let label = if prefix.is_empty() { "env_file".to_owned() } else { format!("{prefix}env_file") };
        out.push(LabeledEnvSource { label, source: EnvSource { file: Some(file.to_owned()), ..EnvSource::default() } });
    }
    if let Some(env) = env.filter(|env| !env.is_empty()) {
        let label = if prefix.is_empty() { "app.env".to_owned() } else { format!("{prefix}env") };
        out.push(LabeledEnvSource { label, source: EnvSource { vars: Some(env.clone()), ..EnvSource::default() } });
    }
    let var_sources = sources.iter().filter(|source| source.vars.is_some()).count();
    let mut index = 0;
    for source in sources {
        let label = match source.file.as_deref().filter(|file| !file.is_empty()) {
            Some(file) => format!("file:{file}"),
            None => {
                index += 1;
                if var_sources > 1 { format!("vars#{index}") } else { "vars".to_owned() }
            }
        };
        out.push(LabeledEnvSource { label: format!("{prefix}{label}"), source: source.clone() });
    }
    out
}

fn merge_checks(base: &[Check], overrides: &[Check]) -> Vec<Check> {
    let mut out = base.to_vec();
    for check in overrides {
        match out.iter_mut().find(|existing| existing.name == check.name) {
            Some(existing) => *existing = check.clone(),
            None => out.push(check.clone()),
        }
    }
    out
}

impl App {
    pub fn pick_mode(&self, requested: Option<&str>) -> Result<Option<String>, String> {
        if let Some(requested) = requested.filter(|mode| !mode.is_empty()) {
            if self.modes.contains_key(requested) {
                return Ok(Some(requested.to_owned()));
            }
            return Err(if self.modes.is_empty() {
                "has no modes; omit mode or add one under modes".to_owned()
            } else {
                format!("has no mode {requested:?} (modes: {})", self.mode_names().join(", "))
            });
        }
        if let Some(default) = self.default_mode.as_deref().filter(|mode| !mode.is_empty()) {
            if !self.modes.contains_key(default) {
                return Err(format!("default_mode {default:?} is not defined under modes"));
            }
            return Ok(Some(default.to_owned()));
        }
        if self.command().is_empty() && self.modes.len() == 1 {
            return Ok(self.modes.keys().next().cloned());
        }
        Ok(None)
    }

    pub fn resolve_mode(&self, requested: Option<&str>) -> Result<ResolvedApp, String> {
        let mode = self.pick_mode(requested)?;
        let mut app = self.clone();
        app.modes.clear();
        app.default_mode = None;
        let mut env_chain = chain("", self.env_file.as_deref(), self.env.as_ref(), self.env_sources());
        if let Some(name) = &mode {
            let selected = &self.modes[name];
            if selected.description.is_some() {
                app.description.clone_from(&selected.description);
            }
            if selected.kind.is_some() {
                app.kind.clone_from(&selected.kind);
            }
            if selected.workdir.as_deref().is_some_and(|dir| !dir.is_empty()) {
                app.workdir.clone_from(&selected.workdir);
            }
            if selected.command.as_ref().is_some_and(|command| !command.is_empty()) {
                app.command.clone_from(&selected.command);
            }
            if selected.readiness.as_ref().is_some_and(|readiness| !readiness.is_empty()) {
                app.readiness.clone_from(&selected.readiness);
            }
            if selected.health_check.is_some() {
                app.health_check.clone_from(&selected.health_check);
            }
            if selected.restart.is_some() {
                app.restart.clone_from(&selected.restart);
            }
            app.checks = Some(merge_checks(self.checks(), selected.checks.as_deref().unwrap_or_default()));
            env_chain.extend(chain(
                &format!("mode:{name}/"),
                selected.env_file.as_deref(),
                selected.env.as_ref(),
                selected.env_sources.as_deref().unwrap_or_default(),
            ));
        }
        Ok(ResolvedApp { app, mode, env_chain })
    }

    pub fn env_lists(&self) -> Vec<&[String]> {
        let mut out: Vec<&[String]> = Vec::new();
        out.extend(self.env.iter().map(|env| env.0.as_slice()));
        out.extend(self.env_sources().iter().filter_map(|source| source.vars.as_ref()).map(|vars| vars.0.as_slice()));
        for mode in self.modes.values() {
            out.extend(mode.env.iter().map(|env| env.0.as_slice()));
            out.extend(mode.env_sources.iter().flatten().filter_map(|source| source.vars.as_ref()).map(|vars| vars.0.as_slice()));
        }
        out
    }

    pub fn expand_env(&mut self, mut expand: impl FnMut(&[String]) -> Result<Vec<String>, String>) -> Result<(), String> {
        let mut apply = |vars: &mut EnvVars| -> Result<(), String> {
            if !vars.is_empty() {
                vars.0 = expand(&vars.0)?;
            }
            Ok(())
        };
        if let Some(env) = &mut self.env {
            apply(env)?;
        }
        for source in self.env_sources.iter_mut().flatten() {
            if let Some(vars) = &mut source.vars {
                apply(vars)?;
            }
        }
        for mode in self.modes.values_mut() {
            if let Some(env) = &mut mode.env {
                apply(env)?;
            }
            for source in mode.env_sources.iter_mut().flatten() {
                if let Some(vars) = &mut source.vars {
                    apply(vars)?;
                }
            }
        }
        Ok(())
    }
}

pub fn port_template_names(entry: &str) -> Vec<String> {
    PORT_TEMPLATE.captures_iter(entry).map(|captures| captures[1].to_owned()).collect()
}

pub fn expand_port_templates(env: &[String], mut allocate: impl FnMut(&str) -> Result<u16, String>) -> Result<Vec<String>, String> {
    env.iter()
        .map(|entry| {
            let mut failure = None;
            let expanded = PORT_TEMPLATE.replace_all(entry, |captures: &regex::Captures<'_>| match allocate(&captures[1]) {
                Ok(port) => port.to_string(),
                Err(err) => {
                    failure.get_or_insert(err);
                    captures[0].to_owned()
                }
            });
            match failure {
                Some(err) => Err(err),
                None => Ok(expanded.into_owned()),
            }
        })
        .collect()
}
