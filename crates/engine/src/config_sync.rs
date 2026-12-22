use std::collections::BTreeMap;
use std::path::Path;

use jk_config::{App, DetectedApp, Format, detect, detect_format, normalize, signature};
use jk_proto::engine::{ConfigProposal, ProposalItem};
use jk_store::{NewRevision, Store};
use serde::Serialize;

use crate::doc;

const HASH_PREFIX: &str = "v2:";

pub const LAYER_PROJECT: &str = "project";
pub const LAYER_WORKSPACE: &str = "workspace";

fn normalized_workdir(workdir: Option<&str>) -> &str {
    match workdir.unwrap_or("") {
        "." => "",
        other => other,
    }
}

pub fn hash_app(app: &App) -> String {
    #[derive(Serialize)]
    struct Key<'a> {
        kind: &'a str,
        workdir: &'a str,
        command: &'a [String],
        readiness: &'a [String],
    }
    let key = Key {
        kind: app.kind.as_deref().unwrap_or(""),
        workdir: normalized_workdir(app.workdir.as_deref()),
        command: app.command(),
        readiness: app.readiness(),
    };
    format!("{HASH_PREFIX}{}", doc::sha256_hex(&serde_json::to_string(&key).unwrap_or_default()))
}

pub fn app_from_detected(detected: &DetectedApp) -> App {
    App {
        kind: Some(detected.kind.clone()),
        workdir: Some(detected.workdir.clone()).filter(|w| !w.is_empty() && w != "."),
        command: Some(detected.command.clone()),
        readiness: Some(detected.readiness.clone()).filter(|r| !r.is_empty()),
        ..App::default()
    }
}

fn apps_equal(current: &App, detected: &DetectedApp) -> bool {
    let want = app_from_detected(detected);
    current.command() == want.command()
        && normalized_workdir(current.workdir.as_deref()) == normalized_workdir(want.workdir.as_deref())
        && current.kind.as_deref().unwrap_or("") == want.kind.as_deref().unwrap_or("")
        && current.readiness() == want.readiness()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncPlan {
    pub write: Option<(String, BTreeMap<String, String>, &'static str)>,
    pub proposal: Option<ConfigProposal>,
    pub clear_proposal: bool,
}

struct Sync<'a> {
    current: &'a BTreeMap<String, App>,
    auto: &'a BTreeMap<String, String>,
    detected: BTreeMap<&'a str, &'a DetectedApp>,
}

impl Sync<'_> {
    fn is_auto(&self, name: &str) -> bool {
        let (Some(app), Some(hash)) = (self.current.get(name), self.auto.get(name)) else { return false };
        if hash.starts_with(HASH_PREFIX) {
            return *hash == hash_app(app);
        }
        self.detected.get(name).is_some_and(|detected| apps_equal(app, detected))
    }

    fn apply(&self, text: &str, auto_only: bool) -> Result<String, String> {
        let mut document = doc::parse(text)?;
        let apps = doc::apps(&mut document);
        for (name, detected) in &self.detected {
            let replace = match self.current.get(*name) {
                None => true,
                Some(current) => (!auto_only || self.is_auto(name)) && !apps_equal(current, detected),
            };
            if replace {
                apps.insert(name, doc::to_item(&app_from_detected(detected))?);
            }
        }
        for name in self.current.keys() {
            if !self.detected.contains_key(name.as_str()) && self.is_auto(name) {
                apps.remove(name);
            }
        }
        Ok(doc::render(&document))
    }
}

fn fresh(detected: &[DetectedApp]) -> Result<(String, BTreeMap<String, String>), String> {
    let mut document = doc::parse("")?;
    let mut auto = BTreeMap::new();
    let apps = doc::apps(&mut document);
    for detected in detected {
        let app = app_from_detected(detected);
        auto.insert(detected.name.clone(), hash_app(&app));
        apps.insert(&detected.name, doc::to_item(&app)?);
    }
    Ok((doc::render(&document), auto))
}

pub fn plan_sync(current_text: &str, auto: &BTreeMap<String, String>, detected: &[DetectedApp], now: i64) -> Result<SyncPlan, String> {
    let empty = current_text.trim().is_empty();
    if empty && detected.is_empty() {
        return Ok(SyncPlan::default());
    }
    if empty {
        let (text, auto) = fresh(detected)?;
        return Ok(SyncPlan { write: Some((text, auto, "auto-generate config")), ..SyncPlan::default() });
    }
    let parsed = jk_config::parse(current_text).map_err(|errors| errors.first().map(ToString::to_string).unwrap_or_default())?;
    let sync = Sync { current: &parsed.apps, auto, detected: detected.iter().map(|d| (d.name.as_str(), d)).collect() };
    let mut actual: Vec<(String, &'static str)> = Vec::new();
    let mut proposed: Vec<ProposalItem> = Vec::new();
    for (name, detected) in &sync.detected {
        match parsed.apps.get(*name) {
            None => actual.push(((*name).to_owned(), "add")),
            Some(current) if apps_equal(current, detected) => {}
            Some(_) if sync.is_auto(name) => actual.push(((*name).to_owned(), "update")),
            Some(_) => proposed.push(ProposalItem {
                app: (*name).to_owned(),
                action: "update".into(),
                reason: "detected command differs from your edited app".into(),
            }),
        }
    }
    for name in parsed.apps.keys() {
        if sync.detected.contains_key(name.as_str()) {
            continue;
        }
        if sync.is_auto(name) {
            actual.push((name.clone(), "remove"));
        } else if auto.contains_key(name) {
            proposed.push(ProposalItem {
                app: name.clone(),
                action: "remove".into(),
                reason: "no longer detected; your edited app kept".into(),
            });
        }
    }
    let mut plan = SyncPlan::default();
    let mut text = current_text.to_owned();
    let mut apps = parsed.apps.clone();
    let mut next_auto = auto.clone();
    if !actual.is_empty() {
        let updated = sync.apply(current_text, true)?;
        if updated != current_text {
            let updated_apps = jk_config::parse(&updated).map(|c| c.apps).unwrap_or_default();
            next_auto.retain(|name, _| updated_apps.contains_key(name));
            for (name, kind) in &actual {
                if *kind == "remove" {
                    next_auto.remove(name);
                } else if let Some(app) = updated_apps.get(name) {
                    next_auto.insert(name.clone(), hash_app(app));
                }
            }
            plan.write = Some((updated.clone(), next_auto.clone(), "auto-sync config"));
            text = updated;
            apps = updated_apps;
        }
    }
    if proposed.is_empty() {
        plan.clear_proposal = !actual.is_empty();
        return Ok(plan);
    }
    let follow = Sync { current: &apps, auto: &next_auto, detected: sync.detected.clone() };
    let toml = follow.apply(&text, false)?;
    proposed.sort_by(|a, b| a.app.cmp(&b.app));
    plan.proposal = Some(ConfigProposal { id: doc::sha256_hex(&toml)[..16].to_owned(), toml, summary: proposed, created_at: now });
    Ok(plan)
}

pub struct ConfigWrite<'a> {
    pub project_id: &'a str,
    pub layer: &'a str,
    pub workspace_id: &'a str,
    pub text: &'a str,
    pub source: &'a str,
    pub session_id: Option<&'a str>,
    pub message: &'a str,
}

pub fn put_config(store: &Store, write: &ConfigWrite<'_>) -> Result<i64, String> {
    let sha = doc::sha256_hex(write.text);
    let revision = NewRevision {
        project_id: write.project_id,
        layer: write.layer,
        content: write.text,
        sha256: &sha,
        valid: true,
        errors: None,
        source: write.source,
        session_id: write.session_id,
        message: Some(write.message).filter(|m| !m.is_empty()),
    };
    store.put_config(&revision, write.workspace_id).map_err(|err| err.to_string())
}

pub fn stored_text(store: &Store, project_id: &str, layer: &str, workspace_id: &str) -> String {
    store.config(project_id, layer, workspace_id).ok().flatten().map(|c| c.content).unwrap_or_default()
}

pub fn project_apps(store: &Store, project_id: &str) -> Result<BTreeMap<String, App>, String> {
    let text = stored_text(store, project_id, LAYER_PROJECT, "");
    if text.trim().is_empty() {
        return Ok(BTreeMap::new());
    }
    jk_config::parse(&text).map(|c| c.apps).map_err(|_| format!("project {project_id} has an invalid config"))
}

pub fn convert_layer(store: &Store, project_id: &str, layer: &str, workspace_id: &str) -> Result<bool, String> {
    let text = stored_text(store, project_id, layer, workspace_id);
    if text.trim().is_empty() || detect_format(&text) != Format::Yaml {
        return Ok(false);
    }
    let normalized = normalize(&text).map_err(|errors| errors.first().map(ToString::to_string).unwrap_or_default())?;
    put_config(
        store,
        &ConfigWrite {
            project_id,
            layer,
            workspace_id,
            text: &normalized.toml,
            source: "migrate",
            session_id: None,
            message: "convert YAML config to TOML",
        },
    )?;
    Ok(true)
}

pub fn convert_stored_configs(store: &Store) -> (usize, Vec<String>) {
    let mut converted = 0;
    let mut failures = Vec::new();
    for project in store.projects().unwrap_or_default() {
        let mut layers = vec![(LAYER_PROJECT, String::new())];
        layers.extend(store.workspaces(&project.id).unwrap_or_default().into_iter().map(|ws| (LAYER_WORKSPACE, ws.id)));
        for (layer, workspace_id) in layers {
            match convert_layer(store, &project.id, layer, &workspace_id) {
                Ok(true) => converted += 1,
                Ok(false) => {}
                Err(err) => failures.push(format!("{} {layer}: {err}", project.name)),
            }
        }
        if let Ok(sync) = store.config_sync(&project.id)
            && let Some(json) = sync.proposal_json
            && let Ok(mut proposal) = serde_json::from_str::<ConfigProposal>(&json)
            && detect_format(&proposal.toml) == Format::Yaml
        {
            match normalize(&proposal.toml) {
                Ok(normalized) => {
                    proposal.toml = normalized.toml;
                    let _ = serde_json::to_string(&proposal).map(|json| store.set_proposal(&project.id, &json));
                }
                Err(_) => {
                    let _ = store.clear_proposal(&project.id);
                }
            }
        }
    }
    (converted, failures)
}

pub fn ensure_config(store: &Store, project_id: &str, workspace_path: &Path) -> bool {
    let run_signature = signature(workspace_path);
    let Ok(sync) = store.config_sync(project_id) else { return false };
    if !run_signature.is_empty() && run_signature == sync.run_signature {
        return false;
    }
    let mark = |auto: &str| {
        let _ = store.put_config_sync(project_id, &run_signature, auto);
    };
    let _ = convert_layer(store, project_id, LAYER_PROJECT, "");
    let current = stored_text(store, project_id, LAYER_PROJECT, "");
    let auto: BTreeMap<String, String> = serde_json::from_str(&sync.auto_apps_json).unwrap_or_default();
    let detected = detect(workspace_path);
    let plan = match plan_sync(&current, &auto, &detected, jiff::Timestamp::now().as_second()) {
        Ok(plan) => plan,
        Err(_) => {
            mark(&sync.auto_apps_json);
            return false;
        }
    };
    let mut written = false;
    let mut auto_json = sync.auto_apps_json.clone();
    if let Some((text, next_auto, message)) = &plan.write {
        let write = ConfigWrite { project_id, layer: LAYER_PROJECT, workspace_id: "", text, source: "auto", session_id: None, message };
        if put_config(store, &write).is_ok() {
            written = true;
            auto_json = serde_json::to_string(next_auto).unwrap_or_else(|_| "{}".into());
        }
    }
    match &plan.proposal {
        Some(proposal) => {
            let _ = serde_json::to_string(proposal).map(|json| store.set_proposal(project_id, &json));
        }
        None if plan.clear_proposal => {
            let _ = store.clear_proposal(project_id);
        }
        None => {}
    }
    mark(&auto_json);
    written
}
