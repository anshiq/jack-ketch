use std::path::{Path, PathBuf};

use jk_store::{Fingerprint, NewWorkspace, Project, Store, StoreError, Workspace};

use crate::git;
use crate::paths::{canonical, dev_ino, relative, within};

pub trait AppDirs {
    fn app_dirs(&self, project_id: &str, workspace_path: &Path) -> Vec<PathBuf>;
}

impl<F: Fn(&str, &Path) -> Vec<PathBuf>> AppDirs for F {
    fn app_dirs(&self, project_id: &str, workspace_path: &Path) -> Vec<PathBuf> {
        self(project_id, workspace_path)
    }
}

pub struct NoApps;

impl AppDirs for NoApps {
    fn app_dirs(&self, _project_id: &str, _workspace_path: &Path) -> Vec<PathBuf> {
        Vec::new()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Located {
    Registered,
    Moved,
    AttachedToAncestor,
    Sibling,
    Fingerprint,
    Rebound,
    Ambiguous,
    New,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolution {
    pub project_id: String,
    pub workspace_id: String,
    pub project_name: Option<String>,
    pub newly_created: bool,
    pub unresolved: Vec<String>,
    pub attached_subpath: Option<PathBuf>,
    pub located: Located,
}

impl Resolution {
    fn existing(workspace: &Workspace, located: Located) -> Self {
        Self {
            project_id: workspace.project_id.clone(),
            workspace_id: workspace.id.clone(),
            project_name: None,
            newly_created: false,
            unresolved: Vec::new(),
            attached_subpath: None,
            located,
        }
    }

    fn created(workspace: &Workspace, located: Located) -> Self {
        Self { newly_created: true, ..Self::existing(workspace, located) }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ResolveError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("path {0} is not valid UTF-8")]
    NonUtf8(PathBuf),
}

pub type Result<T> = std::result::Result<T, ResolveError>;

pub fn workspace_root(cwd: &Path) -> PathBuf {
    if let Some(explicit) = std::env::var_os("JACK_KETCH_PROJECT").filter(|value| !value.is_empty()) {
        return canonical(Path::new(&explicit));
    }
    let resolved = canonical(cwd);
    git::toplevel(&resolved).unwrap_or(resolved)
}

pub struct Resolver<'a> {
    store: &'a Store,
    apps: &'a dyn AppDirs,
}

struct Target {
    path: PathBuf,
    text: String,
    dev_ino: Option<(u64, u64)>,
}

impl<'a> Resolver<'a> {
    pub fn new(store: &'a Store, apps: &'a dyn AppDirs) -> Self {
        Self { store, apps }
    }

    pub fn resolve(&self, root: &Path) -> Result<Resolution> {
        let path = canonical(root);
        let text = path.to_str().ok_or_else(|| ResolveError::NonUtf8(path.clone()))?.to_owned();
        let target = Target { dev_ino: dev_ino(&path), path, text };
        if let Some(workspace) = self.store.workspace_at_path(&target.text)? {
            self.touch(&workspace)?;
            self.store.touch_project(&workspace.project_id)?;
            return Ok(Resolution::existing(&workspace, Located::Registered));
        }
        if let Some(found) = self.moved(&target)? {
            return Ok(found);
        }
        if let Some(found) = self.attach_to_ancestor(&target)? {
            return Ok(found);
        }
        if let Some((common, worktree)) = git::probe(&target.path)
            && let Some(found) = self.by_repository(&target, &common, worktree)?
        {
            return Ok(found);
        }
        self.create_new(&target)
    }

    fn touch(&self, workspace: &Workspace) -> Result<()> {
        Ok(self.store.touch_workspace(&workspace.id)?)
    }

    fn moved(&self, target: &Target) -> Result<Option<Resolution>> {
        let Some((dev, ino)) = target.dev_ino else { return Ok(None) };
        let Some(workspace) = self.store.workspace_by_dev_ino(dev, ino)? else { return Ok(None) };
        if Path::new(&workspace.path).exists() {
            return Ok(None);
        }
        let common = git::probe(&target.path).map(|(common, _)| common);
        self.store.update_workspace_path(&workspace.id, &target.text, dev, ino, common.as_deref().and_then(Path::to_str))?;
        self.touch(&workspace)?;
        Ok(Some(Resolution::existing(&workspace, Located::Moved)))
    }

    fn attach_to_ancestor(&self, target: &Target) -> Result<Option<Resolution>> {
        let mut best: Option<(Workspace, Project)> = None;
        for project in self.store.projects()? {
            for workspace in self.store.workspaces(&project.id)? {
                let base = Path::new(&workspace.path);
                if workspace.path == target.text || !within(base, &target.path) {
                    continue;
                }
                if best.as_ref().is_some_and(|(current, _)| workspace.path.len() <= current.path.len()) {
                    continue;
                }
                if self.apps.app_dirs(&project.id, base).iter().any(|dir| within(&target.path, dir)) {
                    best = Some((workspace, project.clone()));
                }
            }
        }
        let Some((workspace, project)) = best else { return Ok(None) };
        self.touch(&workspace)?;
        self.store.touch_project(&workspace.project_id)?;
        Ok(Some(Resolution {
            project_name: Some(project.name),
            attached_subpath: relative(Path::new(&workspace.path), &target.path),
            ..Resolution::existing(&workspace, Located::AttachedToAncestor)
        }))
    }

    fn by_repository(&self, target: &Target, common: &Path, worktree: bool) -> Result<Option<Resolution>> {
        let common_text = common.to_str().unwrap_or_default();
        let siblings = self.store.workspaces_by_git_common(common_text)?;
        if let Some(same) = siblings.iter().find(|sibling| sibling.path == target.text) {
            self.touch(same)?;
            return Ok(Some(Resolution::existing(same, Located::Registered)));
        }
        if let Some(sibling) = siblings.first() {
            let workspace = self.create_workspace(&sibling.project_id, target, Some(common_text), worktree)?;
            self.record_fingerprints(&workspace.project_id, &target.path)?;
            return Ok(Some(Resolution::created(&workspace, Located::Sibling)));
        }
        let fingerprints = git::fingerprints(&target.path);
        if fingerprints.is_empty() {
            return Ok(None);
        }
        let candidates = self.store.projects_by_fingerprints(&fingerprints)?;
        match candidates.as_slice() {
            [] => Ok(None),
            [chosen] => {
                if let Some(stale) = self.only_missing_workspace(&chosen.id)? {
                    let (dev, ino) = target.dev_ino.unwrap_or((0, 0));
                    self.store.update_workspace_path(&stale.id, &target.text, dev, ino, Some(common_text))?;
                    self.touch(&stale)?;
                    return Ok(Some(Resolution::existing(&stale, Located::Rebound)));
                }
                let workspace = self.create_workspace(&chosen.id, target, Some(common_text), worktree)?;
                self.add_fingerprints(&chosen.id, &fingerprints)?;
                Ok(Some(Resolution::created(&workspace, Located::Fingerprint)))
            }
            _ => {
                let (project, workspace) = self.create_project(target, Some(common_text), worktree)?;
                self.add_fingerprints(&project.id, &fingerprints)?;
                Ok(Some(Resolution {
                    project_name: Some(project.name),
                    unresolved: vec!["ambiguous-fingerprint".into()],
                    ..Resolution::created(&workspace, Located::Ambiguous)
                }))
            }
        }
    }

    fn only_missing_workspace(&self, project_id: &str) -> Result<Option<Workspace>> {
        let workspaces = self.store.workspaces(project_id)?;
        if workspaces.is_empty() || workspaces.iter().any(|workspace| Path::new(&workspace.path).exists()) {
            return Ok(None);
        }
        Ok(workspaces.into_iter().next())
    }

    fn create_new(&self, target: &Target) -> Result<Resolution> {
        let probe = git::probe(&target.path);
        let common = probe.as_ref().and_then(|(common, _)| common.to_str()).map(str::to_owned);
        let worktree = probe.is_some_and(|(_, worktree)| worktree);
        let (project, workspace) = self.create_project(target, common.as_deref(), worktree)?;
        if common.is_some() {
            self.record_fingerprints(&project.id, &target.path)?;
        }
        Ok(Resolution { project_name: Some(project.name), ..Resolution::created(&workspace, Located::New) })
    }

    fn create_project(&self, target: &Target, common: Option<&str>, worktree: bool) -> Result<(Project, Workspace)> {
        let name = target.path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
        let project = self.store.create_project(name)?;
        match self.create_workspace(&project.id, target, common, worktree) {
            Ok(workspace) => Ok((project, workspace)),
            Err(err) => {
                let _ = self.store.forget_project(&project.id);
                Err(err)
            }
        }
    }

    fn create_workspace(&self, project_id: &str, target: &Target, common: Option<&str>, worktree: bool) -> Result<Workspace> {
        let (dev, ino) = target.dev_ino.unwrap_or((0, 0));
        Ok(self.store.create_workspace(&NewWorkspace {
            project_id,
            path: &target.text,
            dev,
            ino,
            git_common_dir: common,
            git_worktree: worktree,
            branch_hint: None,
        })?)
    }

    fn record_fingerprints(&self, project_id: &str, dir: &Path) -> Result<()> {
        self.add_fingerprints(project_id, &git::fingerprints(dir))
    }

    fn add_fingerprints(&self, project_id: &str, fingerprints: &[Fingerprint]) -> Result<()> {
        for fingerprint in fingerprints {
            self.store.add_fingerprint(project_id, &fingerprint.kind, &fingerprint.value, fingerprint.weak)?;
        }
        Ok(())
    }
}
