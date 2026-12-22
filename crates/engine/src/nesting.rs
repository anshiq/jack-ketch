use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use jk_config::App;
use jk_project::{
    AppRef, AppStatus, Placement, Resolution, Resolver, absolute_workdir, classify_apps, find_parent, relative_workdir, within,
};
use jk_proto::engine::{MergeReport, NestedApp, NestedProject, NestedSide};
use jk_store::Workspace;
use jk_supervisor::Status;
use toml_edit::{DocumentMut, Item, Table, value};

use crate::config_sync::{LAYER_PROJECT, project_apps, stored_text};
use crate::doc;
use crate::engine::{ApplyConfig, Engine, EngineError, Result};

fn app_refs(apps: &BTreeMap<String, App>) -> Vec<AppRef> {
    apps.iter()
        .map(|(name, app)| AppRef { name: name.clone(), workdir: app.workdir().to_owned(), command: app.command().to_vec() })
        .collect()
}

fn to_api(item: jk_project::NestedApp) -> NestedApp {
    NestedApp {
        name: item.name,
        workdir: item.workdir.display().to_string(),
        status: item.status.as_str().to_owned(),
        parent_app: item.parent_app.unwrap_or_default(),
        detail: item.detail.unwrap_or_default(),
    }
}

fn semantic(item: &Item) -> Option<toml::Value> {
    let mut doc = DocumentMut::new();
    doc.insert("v", item.clone());
    toml::from_str::<toml::Table>(&doc.to_string()).ok().and_then(|mut table| table.remove("v"))
}

fn empty(item: &Item) -> bool {
    match semantic(item) {
        None => true,
        Some(toml::Value::String(text)) => text.is_empty(),
        Some(toml::Value::Integer(number)) => number == 0,
        Some(toml::Value::Boolean(flag)) => !flag,
        Some(toml::Value::Array(items)) => items.is_empty(),
        Some(toml::Value::Table(table)) => table.is_empty(),
        Some(_) => false,
    }
}

fn merge_missing(destination: &mut Table, source: &Table, path: &str, conflicts: &mut Vec<String>) {
    for (key, incoming) in source.iter() {
        if path.is_empty() && key == "workdir" {
            continue;
        }
        let full = if path.is_empty() { key.to_owned() } else { format!("{path}.{key}") };
        let existing = destination.get(key);
        match existing {
            None => {
                if !empty(incoming) {
                    destination.insert(key, incoming.clone());
                }
            }
            Some(current) if empty(current) => {
                if !empty(incoming) {
                    destination.insert(key, incoming.clone());
                }
            }
            Some(current) if current.is_table_like() && incoming.is_table_like() && (key == "modes" || path == "modes") => {
                let Some(source_table) = incoming.as_table() else { continue };
                if let Some(target) = destination.get_mut(key).and_then(Item::as_table_mut) {
                    merge_missing(target, source_table, &full, conflicts);
                }
            }
            Some(current) if empty(incoming) || semantic(current) == semantic(incoming) => {}
            Some(_) => conflicts.push(full),
        }
    }
}

struct Plan {
    report: MergeReport,
    toml: String,
    child_workspaces: Vec<Workspace>,
}

impl Engine {
    pub fn resolve_workspace(&self, path: &Path) -> Result<Resolution> {
        let store = Arc::clone(self.store());
        let apps = move |project_id: &str, workspace: &Path| -> Vec<PathBuf> {
            project_apps(&store, project_id).unwrap_or_default().values().map(|app| absolute_workdir(workspace, app.workdir())).collect()
        };
        Resolver::new(self.store(), &apps).resolve(&jk_project::workspace_root(path)).map_err(|err| EngineError(err.to_string()))
    }

    fn side_of(&self, workspace: &Workspace) -> NestedSide {
        NestedSide {
            project_id: workspace.project_id.clone(),
            project_name: self.store().project(&workspace.project_id).ok().flatten().map(|p| p.name).unwrap_or_default(),
            workspace_id: workspace.id.clone(),
            path: workspace.path.clone(),
        }
    }

    fn running_in(&self, workspace_id: &str) -> usize {
        self.loaded_workspace(workspace_id)
            .and_then(|w| w.loaded_runtime())
            .map(|runtime| {
                runtime
                    .manager()
                    .list()
                    .iter()
                    .filter(|p| matches!(p.info().status, Status::Running | Status::Starting | Status::Stopping))
                    .count()
            })
            .unwrap_or(0)
    }

    pub fn nested_projects(&self) -> Result<Vec<NestedProject>> {
        let store = self.store();
        let mut entries: Vec<(Workspace, Vec<AppRef>)> = Vec::new();
        for project in store.projects().map_err(|err| EngineError(err.to_string()))? {
            let apps = app_refs(&project_apps(store, &project.id).unwrap_or_default());
            for workspace in store.workspaces(&project.id).unwrap_or_default() {
                entries.push((workspace, apps.clone()));
            }
        }
        let paths: Vec<PathBuf> = entries.iter().map(|(w, _)| PathBuf::from(&w.path)).collect();
        let placements: Vec<Placement<'_>> = entries
            .iter()
            .zip(&paths)
            .map(|((w, apps), path)| Placement { project_id: &w.project_id, workspace_path: path, apps })
            .collect();
        let mut out = Vec::new();
        for (index, (child, child_apps)) in entries.iter().enumerate() {
            let Some(parent_index) = find_parent(index, &placements) else { continue };
            let (parent, parent_apps) = &entries[parent_index];
            out.push(NestedProject {
                child: self.side_of(child),
                parent: self.side_of(parent),
                apps: classify_apps(Path::new(&parent.path), parent_apps, Path::new(&child.path), child_apps)
                    .into_iter()
                    .map(to_api)
                    .collect(),
                running: self.running_in(&child.id),
            });
        }
        out.sort_by(|a, b| a.child.path.cmp(&b.child.path));
        Ok(out)
    }

    fn plan_merge(&self, child_id: &str, parent_id: &str) -> Result<Plan> {
        if child_id.is_empty() || parent_id.is_empty() || child_id == parent_id {
            return Err("invalid_argument: child and parent must be two different projects".into());
        }
        let store = self.store();
        let child_workspaces = store.workspaces(child_id).unwrap_or_default();
        if child_workspaces.is_empty() {
            return Err(format!("child project {child_id} has no live workspace").into());
        }
        let parent_workspaces = store.workspaces(parent_id).unwrap_or_default();
        if parent_workspaces.is_empty() {
            return Err(format!("parent project {parent_id} has no live workspace").into());
        }
        let mut pair: Option<(&Workspace, &Workspace)> = None;
        for child in &child_workspaces {
            for parent in &parent_workspaces {
                if parent.path != child.path
                    && within(Path::new(&parent.path), Path::new(&child.path))
                    && pair.is_none_or(|(p, _)| parent.path.len() > p.path.len())
                {
                    pair = Some((parent, child));
                }
            }
        }
        let Some((parent_ws, child_ws)) = pair else {
            return Err(format!(
                "invalid_argument: no workspace of project {child_id} is located inside a workspace of project {parent_id}"
            )
            .into());
        };
        let child_apps = project_apps(store, child_id)?;
        let parent_apps = project_apps(store, parent_id)?;
        let child_doc = doc::parse(&stored_text(store, child_id, LAYER_PROJECT, ""))?;
        let mut parent_doc = doc::parse(&stored_text(store, parent_id, LAYER_PROJECT, ""))?;
        let mut report = MergeReport { child: self.side_of(child_ws), parent: self.side_of(parent_ws), ..MergeReport::default() };
        let child_tables = child_doc.get("apps").and_then(Item::as_table).cloned().unwrap_or_default();
        let parent_tables = doc::apps(&mut parent_doc);
        let mut classified =
            classify_apps(Path::new(&parent_ws.path), &app_refs(&parent_apps), Path::new(&child_ws.path), &app_refs(&child_apps));
        for item in &mut classified {
            let Some(child_table) = child_tables.get(&item.name).and_then(Item::as_table) else { continue };
            match item.status {
                AppStatus::Duplicate | AppStatus::Conflict => {
                    let parent_name = item.parent_app.clone().unwrap_or_default();
                    let mut conflicts = Vec::new();
                    if let Some(target) = parent_tables.get_mut(&parent_name).and_then(Item::as_table_mut) {
                        merge_missing(target, child_table, "", &mut conflicts);
                    }
                    if parent_name != item.name {
                        report.renamed.insert(item.name.clone(), parent_name);
                    }
                    if !conflicts.is_empty() {
                        let detail = format!("{} kept parent value for: {}", item.detail.clone().unwrap_or_default(), conflicts.join(", "));
                        item.detail = Some(detail.trim().to_owned());
                    }
                }
                AppStatus::Unique => {
                    let mut target = item.name.clone();
                    if parent_tables.contains_key(&target) {
                        target = format!("{}-{}", report.child.project_name, item.name);
                        let mut n = 2;
                        while parent_tables.contains_key(&target) {
                            target = format!("{}-{}-{n}", report.child.project_name, item.name);
                            n += 1;
                        }
                        report.renamed.insert(item.name.clone(), target.clone());
                        item.detail = Some(format!("added as {target} (name already used in parent)"));
                    }
                    let mut clone = child_table.clone();
                    clone.set_position(None);
                    clone.decor_mut().set_prefix("\n");
                    let relative = relative_workdir(Path::new(&parent_ws.path), &item.workdir);
                    if relative.is_empty() {
                        clone.remove("workdir");
                    } else {
                        clone.insert("workdir", value(relative));
                    }
                    parent_tables.insert(&target, Item::Table(clone));
                }
            }
        }
        report.apps = classified
            .into_iter()
            .map(|item| {
                let added = item.status == AppStatus::Unique && child_tables.contains_key(&item.name);
                let mut api = to_api(item);
                if added {
                    api.status = "added".into();
                }
                api
            })
            .collect();
        let toml = doc::render(&parent_doc);
        if let Some(error) = jk_config::validate(&toml).into_iter().next() {
            return Err(format!("merged config would be invalid: {error}").into());
        }
        report.toml = toml.clone();
        report.credentials = store.credentials(child_id).map(|c| c.len()).unwrap_or(0);
        report.running = child_workspaces.iter().map(|ws| self.running_in(&ws.id)).sum();
        Ok(Plan { report, toml, child_workspaces })
    }

    pub fn preview_nested_merge(&self, child_id: &str, parent_id: &str) -> Result<MergeReport> {
        Ok(self.plan_merge(child_id, parent_id)?.report)
    }

    pub async fn merge_nested_project(&self, child_id: &str, parent_id: &str, session_id: Option<&str>) -> Result<MergeReport> {
        let Plan { mut report, toml, child_workspaces } = self.plan_merge(child_id, parent_id)?;
        if report.running > 0 {
            return Err(format!(
                "failed_precondition: stop the {} running process(es) in {} before merging",
                report.running, report.child.project_name
            )
            .into());
        }
        let message = format!("merge nested project {} into {}", report.child.project_name, report.parent.project_name);
        let (revision, _) = self
            .apply_config(&ApplyConfig {
                project_id: parent_id,
                layer: LAYER_PROJECT,
                workspace_id: "",
                text: &toml,
                source: "merge",
                session_id,
                message: &message,
                restart_affected: false,
            })
            .await?;
        report.revision = revision;
        let renamed = report.renamed.clone().into_iter().collect();
        let (moved, skipped) = self.store().move_credentials(child_id, parent_id, &renamed).map_err(|err| EngineError(err.to_string()))?;
        report.moved = moved;
        report.skipped = skipped;
        for workspace in &child_workspaces {
            let _ = self.store().mark_workspace_missing(&workspace.id);
            self.unload(&workspace.id).await;
        }
        self.store().forget_project(child_id).map_err(|err| EngineError(err.to_string()))?;
        report.applied = true;
        report.toml.clear();
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_fills_gaps_and_reports_conflicts() {
        let mut parent = doc::parse(
            "[apps.api]\ncommand = [\"npm\", \"start\"]\ndescription = \"\"\n[apps.api.modes.dev]\ncommand = [\"npm\", \"run\", \"dev\"]\n",
        )
        .expect("parent");
        let child = doc::parse(
            "[apps.api]\ncommand = [\"npm\", \"start\"]\nworkdir = \"x\"\ndescription = \"API\"\nreadiness = [\"ready\"]\nlifetime = \"session\"\n[apps.api.modes.dev]\ncommand = [\"npm\", \"run\", \"other\"]\n[apps.api.modes.prod]\ncommand = [\"node\", \"dist\"]\n",
        )
        .expect("child");
        let source = child["apps"]["api"].as_table().expect("table").clone();
        let target = parent["apps"]["api"].as_table_mut().expect("table");
        let mut conflicts = Vec::new();
        merge_missing(target, &source, "", &mut conflicts);
        assert_eq!(conflicts, ["modes.dev.command"]);
        let merged = jk_config::parse(&doc::render(&parent)).expect("valid").apps.remove("api").expect("api");
        assert_eq!(merged.description.as_deref(), Some("API"));
        assert_eq!(merged.readiness(), ["ready"]);
        assert_eq!(merged.lifetime(), "session");
        assert_eq!(merged.workdir(), "");
        assert_eq!(merged.modes["dev"].command.as_deref(), Some(["npm".to_owned(), "run".to_owned(), "dev".to_owned()].as_slice()));
        assert!(merged.modes.contains_key("prod"));
    }
}
