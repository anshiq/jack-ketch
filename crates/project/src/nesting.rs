use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::paths::{clean, within};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppRef {
    pub name: String,
    pub workdir: String,
    pub command: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppStatus {
    Duplicate,
    Conflict,
    Unique,
}

impl AppStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Duplicate => "duplicate",
            Self::Conflict => "conflict",
            Self::Unique => "unique",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NestedApp {
    pub name: String,
    pub workdir: PathBuf,
    pub status: AppStatus,
    pub parent_app: Option<String>,
    pub detail: Option<String>,
}

#[derive(Clone, Copy, Debug)]
pub struct Placement<'a> {
    pub project_id: &'a str,
    pub workspace_path: &'a Path,
    pub apps: &'a [AppRef],
}

pub fn absolute_workdir(workspace: &Path, workdir: &str) -> PathBuf {
    match workdir {
        "" | "." | "./" => clean(workspace),
        relative if !Path::new(relative).is_absolute() => clean(&workspace.join(relative)),
        absolute => clean(Path::new(absolute)),
    }
}

pub fn relative_workdir(root: &Path, absolute: &Path) -> String {
    absolute.strip_prefix(root).ok().map(|rel| rel.to_string_lossy().into_owned()).unwrap_or_default()
}

fn key(workspace: &Path, app: &AppRef) -> (PathBuf, Vec<String>) {
    (absolute_workdir(workspace, &app.workdir), app.command.clone())
}

pub fn classify_apps(parent_path: &Path, parent_apps: &[AppRef], child_path: &Path, child_apps: &[AppRef]) -> Vec<NestedApp> {
    let by_key: HashMap<_, &str> = parent_apps.iter().map(|app| (key(parent_path, app), app.name.as_str())).collect();
    let by_name_dir: HashMap<_, &str> =
        parent_apps.iter().map(|app| ((app.name.as_str(), absolute_workdir(parent_path, &app.workdir)), app.name.as_str())).collect();
    let mut sorted: Vec<&AppRef> = child_apps.iter().collect();
    sorted.sort_by(|a, b| a.name.cmp(&b.name));
    sorted
        .into_iter()
        .map(|app| {
            let workdir = absolute_workdir(child_path, &app.workdir);
            let (status, parent_app, detail) = if let Some(parent) = by_key.get(&key(child_path, app)) {
                (AppStatus::Duplicate, Some((*parent).to_owned()), None)
            } else if let Some(parent) = by_name_dir.get(&(app.name.as_str(), workdir.clone())) {
                (AppStatus::Conflict, Some((*parent).to_owned()), Some("same app name and workdir, different command".to_owned()))
            } else {
                (AppStatus::Unique, None, None)
            };
            NestedApp { name: app.name.clone(), workdir, status, parent_app, detail }
        })
        .collect()
}

pub fn find_parent(child: usize, placements: &[Placement<'_>]) -> Option<usize> {
    let me = placements.get(child)?;
    let mut parent: Option<usize> = None;
    for (index, candidate) in placements.iter().enumerate() {
        if candidate.project_id == me.project_id
            || candidate.workspace_path == me.workspace_path
            || !within(candidate.workspace_path, me.workspace_path)
        {
            continue;
        }
        let covers = candidate.apps.iter().any(|app| within(me.workspace_path, &absolute_workdir(candidate.workspace_path, &app.workdir)));
        if !covers {
            continue;
        }
        if parent.is_none_or(|current| candidate.workspace_path.as_os_str().len() > placements[current].workspace_path.as_os_str().len()) {
            parent = Some(index);
        }
    }
    parent
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str, workdir: &str, command: &[&str]) -> AppRef {
        AppRef { name: name.into(), workdir: workdir.into(), command: command.iter().map(|part| (*part).to_owned()).collect() }
    }

    #[test]
    fn workdirs_resolve_relative_to_the_workspace() {
        let ws = Path::new("/repo");
        assert_eq!(absolute_workdir(ws, ""), PathBuf::from("/repo"));
        assert_eq!(absolute_workdir(ws, "./"), PathBuf::from("/repo"));
        assert_eq!(absolute_workdir(ws, "apps/web/../api"), PathBuf::from("/repo/apps/api"));
        assert_eq!(absolute_workdir(ws, "/elsewhere"), PathBuf::from("/elsewhere"));
        assert_eq!(relative_workdir(ws, Path::new("/repo/apps/api")), "apps/api");
        assert_eq!(relative_workdir(ws, Path::new("/repo")), "");
    }

    #[test]
    fn classification_detects_duplicates_conflicts_and_unique_apps() {
        let parent = [app("api", "services/api", &["npm", "run", "dev"]), app("web", "services/web", &["npm", "start"])];
        let child =
            [app("server", ".", &["npm", "run", "dev"]), app("web", "../web", &["vite"]), app("worker", "worker", &["node", "w.js"])];
        let out = classify_apps(Path::new("/repo"), &parent, Path::new("/repo/services/api"), &child);
        let summary: Vec<_> = out.iter().map(|a| (a.name.as_str(), a.status, a.parent_app.as_deref())).collect();
        assert_eq!(
            summary,
            [("server", AppStatus::Duplicate, Some("api")), ("web", AppStatus::Conflict, Some("web")), ("worker", AppStatus::Unique, None)]
        );
        assert_eq!(out[2].workdir, PathBuf::from("/repo/services/api/worker"));
    }

    #[test]
    fn parent_must_contain_the_child_and_define_an_app_inside_it() {
        let covering = [app("api", "services/api", &["x"])];
        let nearer = [app("api", "api", &["x"])];
        let unrelated = [app("docs", "docs", &["x"])];
        let placements = [
            Placement { project_id: "child", workspace_path: Path::new("/repo/services/api"), apps: &[] },
            Placement { project_id: "root", workspace_path: Path::new("/repo"), apps: &covering },
            Placement { project_id: "services", workspace_path: Path::new("/repo/services"), apps: &nearer },
            Placement { project_id: "docs", workspace_path: Path::new("/repo/services/a"), apps: &unrelated },
        ];
        assert_eq!(find_parent(0, &placements), Some(2));
        assert_eq!(find_parent(1, &placements), None);
        let only_unrelated = [placements[0], placements[3]];
        assert_eq!(find_parent(0, &only_unrelated), None);
    }
}
