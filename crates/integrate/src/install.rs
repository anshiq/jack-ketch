use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::diff::unified;
use crate::entry::{ServerSpec, entry};
use crate::harness::{Format, Harness, SERVER_NAME, Scope, Target, lookup};
use crate::paths::PathEnv;
use crate::{instructions, jsonc, toml};

#[derive(Clone, Debug, Default)]
pub struct Options {
    pub project_dir: String,
    pub command: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    pub harness: String,
    pub scope: Scope,
    pub path: String,
    pub existed: bool,
    pub changed: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub diff: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub backup: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub restart_hint: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub note: String,
    #[serde(skip)]
    before: String,
    #[serde(skip)]
    after: String,
}

impl Change {
    pub fn after(&self) -> &str {
        &self.after
    }
}

pub struct Resolved {
    pub harness: Harness,
    pub target: Target,
    pub project: String,
}

pub fn target_for(id: &str, scope: Scope, options: &Options) -> Result<Resolved, String> {
    let harness = lookup(id).ok_or_else(|| format!("unknown agent {id:?} (run `jack-ketch integrate list`)"))?;
    if harness.tier != 1 {
        return Err(format!("{} needs manual setup: {}", harness.display_name, harness.manual_steps));
    }
    let Some(target) = harness.target(scope).cloned() else {
        let names: Vec<&str> = harness.scope_list().into_iter().map(Scope::as_str).collect();
        return Err(format!("{} does not support {scope} scope (supported: {})", harness.display_name, names.join(", ")));
    };
    let mut project = String::new();
    if scope != Scope::User {
        if options.project_dir.is_empty() {
            return Err(format!("{scope} scope needs a project directory"));
        }
        project = std::path::absolute(&options.project_dir).map_err(|err| err.to_string())?.display().to_string();
    }
    Ok(Resolved { harness, target, project })
}

pub fn candidates(target: &Target, env: &PathEnv) -> Vec<PathBuf> {
    target.paths.iter().map(|spec| spec.template()).filter(|t| !t.is_empty()).map(|t| env.expand(t)).collect()
}

fn parent_exists(path: &Path) -> bool {
    path.parent().is_some_and(Path::is_dir)
}

pub fn target_paths(target: &Target, env: &PathEnv, remove: bool) -> Result<Vec<PathBuf>, String> {
    let all = candidates(target, env);
    let Some(first) = all.first().cloned() else { return Err("no config location for this operating system".into()) };
    let existing: Vec<PathBuf> = all.iter().filter(|p| p.is_file()).cloned().collect();
    if remove {
        return Ok(match (existing.is_empty(), target.fanout) {
            (true, _) => vec![first],
            (false, true) => existing,
            (false, false) => existing.into_iter().take(1).collect(),
        });
    }
    if target.fanout {
        let out: Vec<PathBuf> = all.iter().filter(|p| p.is_file() || parent_exists(p)).cloned().collect();
        return Ok(if out.is_empty() { vec![first] } else { out });
    }
    if let Some(found) = existing.into_iter().next() {
        return Ok(vec![found]);
    }
    Ok(vec![all.into_iter().find(|p| parent_exists(p)).unwrap_or(first)])
}

pub fn key_path(target: &Target, project: &str) -> Vec<String> {
    target.key_path.iter().map(|k| if *k == "{project}" { project.to_owned() } else { (*k).to_owned() }).collect()
}

pub fn server_spec(harness: &Harness, target: &Target, options: &Options) -> Result<ServerSpec, String> {
    let command = if options.command.is_empty() { crate::command::resolve(target.portable)? } else { options.command.clone() };
    Ok(ServerSpec { command, args: vec!["serve".into(), "--harness".into(), harness.id.into()], env: Default::default() })
}

fn finish_json(text: String, format: Format) -> String {
    if format == Format::Json && serde_json::from_str::<serde_json::Value>(&text).is_err() { jsonc::standardize(&text) } else { text }
}

pub fn upsert(harness: &Harness, target: &Target, base: &str, keys: &[String], spec: &ServerSpec) -> Result<String, String> {
    match target.format {
        Format::Json | Format::Jsonc => {
            let mut doc = jsonc::Doc::parse(base)?;
            doc.upsert(keys, SERVER_NAME, &entry(harness.dialect, spec))?;
            Ok(finish_json(doc.text().to_owned(), target.format))
        }
        Format::Toml => toml::upsert(base, &toml::codex_block(spec)),
    }
}

fn remove_entry(target: &Target, before: &str, keys: &[String]) -> Result<String, String> {
    match target.format {
        Format::Json | Format::Jsonc => {
            let mut doc = jsonc::Doc::parse(before)?;
            if !doc.remove(keys, SERVER_NAME)? {
                return Ok(before.to_owned());
            }
            Ok(finish_json(doc.text().to_owned(), target.format))
        }
        Format::Toml => toml::remove(before),
    }
}

pub fn read(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(format!("{}: {err}", path.display())),
    }
}

pub fn instruction_path(harness: &Harness, env: &PathEnv) -> Option<PathBuf> {
    let primary: Vec<PathBuf> =
        harness.instructions.iter().map(|p| p.template()).filter(|t| !t.is_empty()).map(|t| env.expand(t)).collect();
    primary.iter().find(|p| p.is_file()).or_else(|| primary.iter().find(|p| parent_exists(p))).or_else(|| primary.first()).cloned()
}

fn plan_instructions(harness: &Harness, env: &PathEnv, remove: bool) -> Result<Option<Change>, String> {
    let Some(path) = instruction_path(harness, env) else { return Ok(None) };
    let before = read(&path)?;
    let existed = before.is_some();
    let before = before.unwrap_or_default();
    let shown = path.display().to_string();
    let after = if remove {
        let (text, removed) = instructions::strip(&before).map_err(|err| format!("{shown}: {err}"))?;
        if !removed {
            return Ok(None);
        }
        text
    } else {
        instructions::upsert(&before).map_err(|err| format!("{shown}: {err}"))?
    };
    if existed && before == after {
        return Ok(None);
    }
    Ok(Some(Change {
        harness: harness.id.into(),
        scope: Scope::User,
        diff: unified(&shown, &before, &after),
        path: shown,
        existed,
        changed: true,
        backup: String::new(),
        restart_hint: String::new(),
        note: String::new(),
        before,
        after,
    }))
}

pub fn plan(id: &str, scope: Scope, options: &Options, remove: bool) -> Result<Vec<Change>, String> {
    let Resolved { harness, target, project } = target_for(id, scope, options)?;
    let env = PathEnv::current(&project);
    let paths = target_paths(&target, &env, remove).map_err(|err| format!("{}: {err}", harness.display_name))?;
    let spec = if remove { ServerSpec::default() } else { server_spec(&harness, &target, options)? };
    let keys = key_path(&target, &project);
    let mut out = Vec::with_capacity(paths.len() + 1);
    for path in paths {
        let shown = path.display().to_string();
        let before = read(&path)?;
        let existed = before.is_some();
        let before = before.unwrap_or_default();
        let mut change = Change {
            harness: harness.id.into(),
            scope,
            path: shown.clone(),
            existed,
            changed: false,
            diff: String::new(),
            backup: String::new(),
            restart_hint: harness.restart_hint.into(),
            note: target.note.into(),
            before: before.clone(),
            after: before.clone(),
        };
        if remove {
            if existed {
                change.after = remove_entry(&target, &before, &keys).map_err(|err| format!("{shown}: {err}"))?;
                change.changed = change.after != before;
            }
        } else {
            change.after = upsert(&harness, &target, &before, &keys, &spec).map_err(|err| format!("{shown}: {err}"))?;
            change.changed = !existed || change.after != before;
        }
        if change.changed {
            change.diff = unified(&shown, &before, &change.after);
        }
        out.push(change);
    }
    if scope == Scope::User
        && let Some(change) = plan_instructions(&harness, &env, remove)?
    {
        out.push(change);
    }
    Ok(out)
}

fn write_atomic(path: &Path, data: &str) -> std::io::Result<()> {
    let mode = std::fs::metadata(path).ok().map(|m| m.permissions());
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = dir.join(format!(".{name}.tmp-{}", std::process::id()));
    let result = (|| {
        std::fs::write(&tmp, data)?;
        std::fs::File::open(&tmp)?.sync_all()?;
        if let Some(mode) = mode {
            std::fs::set_permissions(&tmp, mode)?;
        }
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn write_config(path: &Path, data: &str) -> Result<(), String> {
    let target = if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        std::fs::canonicalize(path).map_err(|err| err.to_string())?
    } else {
        path.to_path_buf()
    };
    write_atomic(&target, data).map_err(|err| {
        if matches!(err.kind(), std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem) {
            format!(
                "{} is not writable (it may be managed by Nix/home-manager or another tool); add the entry from `jack-ketch integrate show` to that configuration instead: {err}",
                path.display()
            )
        } else {
            format!("{}: {err}", path.display())
        }
    })
}

pub fn apply(id: &str, scope: Scope, options: &Options, remove: bool) -> Result<Vec<Change>, String> {
    for _ in 0..3 {
        let mut changes = plan(id, scope, options, remove)?;
        let mut conflict = false;
        for change in &mut changes {
            if !change.changed {
                continue;
            }
            let path = PathBuf::from(&change.path);
            if read(&path)?.unwrap_or_default() != change.before {
                conflict = true;
                break;
            }
            if change.existed {
                let backup = format!("{}.jack-ketch.bak", change.path);
                std::fs::write(&backup, &change.before).map_err(|err| format!("{backup}: {err}"))?;
                change.backup = backup;
            }
            write_config(&path, &change.after)?;
        }
        if !conflict {
            return Ok(changes);
        }
    }
    Err("the config file kept changing while jack-ketch was writing it; close the agent and retry".into())
}
