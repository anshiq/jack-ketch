use std::path::{Path, PathBuf};
use std::process::Command;

use jk_project::{AppDirs, Located, NoApps, Resolver, workspace_root};
use jk_store::Store;

struct Sandbox(PathBuf);

impl Sandbox {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("jk-resolve-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("sandbox");
        Self(jk_paths::canonicalize(&dir).expect("canonical sandbox"))
    }

    fn dir(&self, relative: &str) -> PathBuf {
        let path = self.0.join(relative);
        std::fs::create_dir_all(&path).expect("mkdir");
        path
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn git_available() -> bool {
    Command::new("git").arg("--version").output().is_ok_and(|out| out.status.success())
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "user.email=t@example.com", "-c", "user.name=t", "-c", "init.defaultBranch=main", "-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

fn repo(path: &Path) {
    git(path, &["init", "-q"]);
    std::fs::write(path.join("README"), "hi").expect("file");
    git(path, &["add", "."]);
    git(path, &["commit", "-q", "-m", "root"]);
    git(path, &["remote", "add", "origin", "git@github.com:acme/shop.git"]);
}

fn text(path: &Path) -> &str {
    path.to_str().expect("utf8 path")
}

#[test]
fn plain_folder_creates_then_reuses_a_project() {
    let sandbox = Sandbox::new("plain");
    let store = Store::open_in_memory().expect("store");
    let resolver = Resolver::new(&store, &NoApps);
    let folder = sandbox.dir("shop");
    let first = resolver.resolve(&folder).expect("resolves");
    assert_eq!((first.located.clone(), first.newly_created, first.project_name.as_deref()), (Located::New, true, Some("shop")));
    let second = resolver.resolve(&folder.join("..").join("shop")).expect("resolves again");
    assert_eq!((second.located, second.newly_created), (Located::Registered, false));
    assert_eq!((second.project_id, second.workspace_id), (first.project_id, first.workspace_id));
}

#[cfg(unix)]
#[test]
fn renamed_folder_keeps_its_project_via_dev_ino() {
    let sandbox = Sandbox::new("moved");
    let store = Store::open_in_memory().expect("store");
    let resolver = Resolver::new(&store, &NoApps);
    let before = sandbox.dir("before");
    let original = resolver.resolve(&before).expect("resolves");
    let after = sandbox.0.join("after");
    std::fs::rename(&before, &after).expect("rename");
    let moved = resolver.resolve(&after).expect("resolves moved");
    assert_eq!(moved.located, Located::Moved);
    assert_eq!(moved.workspace_id, original.workspace_id);
    assert_eq!(store.workspace(&moved.workspace_id).expect("query").expect("exists").path, text(&after));
}

#[test]
fn a_new_folder_is_not_claimed_by_a_deleted_project() {
    let sandbox = Sandbox::new("unrelated");
    let store = Store::open_in_memory().expect("store");
    let resolver = Resolver::new(&store, &NoApps);
    let gone = sandbox.dir("gone");
    let original = resolver.resolve(&gone).expect("resolves");
    let fresh_dir = sandbox.dir("fresh");
    std::fs::remove_dir_all(&gone).expect("delete");
    let fresh = resolver.resolve(&fresh_dir).expect("resolves fresh");
    assert_eq!(fresh.located, Located::New);
    assert_ne!(fresh.workspace_id, original.workspace_id);
}

fn parent_apps(sandbox: &Sandbox) -> impl AppDirs + '_ {
    move |_project: &str, workspace: &Path| {
        if workspace == sandbox.0.join("mono") { vec![workspace.join("services/api"), workspace.join("web")] } else { Vec::new() }
    }
}

#[test]
fn folder_inside_a_project_that_runs_it_attaches_to_that_project() {
    let sandbox = Sandbox::new("attach");
    let store = Store::open_in_memory().expect("store");
    let apps = parent_apps(&sandbox);
    let resolver = Resolver::new(&store, &apps);
    let parent = resolver.resolve(&sandbox.dir("mono")).expect("parent");
    let api = resolver.resolve(&sandbox.dir("mono/services/api")).expect("api");
    assert_eq!(api.located, Located::AttachedToAncestor);
    assert_eq!((api.project_id.as_str(), api.workspace_id.as_str()), (parent.project_id.as_str(), parent.workspace_id.as_str()));
    assert_eq!(api.attached_subpath, Some(PathBuf::from("services/api")));
    let services = resolver.resolve(&sandbox.dir("mono/services")).expect("services");
    assert_eq!(services.attached_subpath, Some(PathBuf::from("services")));
    assert_eq!(store.workspaces(&parent.project_id).expect("workspaces").len(), 1);
}

#[test]
fn nesting_without_app_coverage_stays_independent() {
    let sandbox = Sandbox::new("independent");
    let store = Store::open_in_memory().expect("store");
    let apps = parent_apps(&sandbox);
    let resolver = Resolver::new(&store, &apps);
    let parent = resolver.resolve(&sandbox.dir("mono")).expect("parent");
    let docs = resolver.resolve(&sandbox.dir("mono/docs")).expect("docs");
    assert_eq!(docs.located, Located::New);
    assert_ne!(docs.project_id, parent.project_id);
}

#[test]
fn an_already_registered_nested_folder_keeps_its_own_project() {
    let sandbox = Sandbox::new("existing-nested");
    let store = Store::open_in_memory().expect("store");
    let nested = Resolver::new(&store, &NoApps).resolve(&sandbox.dir("mono/web")).expect("nested first");
    let apps = parent_apps(&sandbox);
    let resolver = Resolver::new(&store, &apps);
    resolver.resolve(&sandbox.dir("mono")).expect("parent");
    let again = resolver.resolve(&sandbox.0.join("mono/web")).expect("nested again");
    assert_eq!((again.located, again.project_id), (Located::Registered, nested.project_id));
}

#[test]
fn the_nearest_enclosing_project_wins() {
    let sandbox = Sandbox::new("nearest");
    let store = Store::open_in_memory().expect("store");
    let apps = |_project: &str, workspace: &Path| vec![workspace.join("x")];
    let resolver = Resolver::new(&store, &apps);
    resolver.resolve(&sandbox.dir("a")).expect("outer");
    let inner = Resolver::new(&store, &NoApps).resolve(&sandbox.dir("a/b")).expect("inner");
    let deep = resolver.resolve(&sandbox.dir("a/b/x")).expect("deep");
    assert_eq!((deep.workspace_id, deep.attached_subpath), (inner.workspace_id, Some(PathBuf::from("x"))));
}

#[test]
fn git_worktrees_join_the_main_checkout_project() {
    if !git_available() {
        return;
    }
    let sandbox = Sandbox::new("worktree");
    let store = Store::open_in_memory().expect("store");
    let resolver = Resolver::new(&store, &NoApps);
    let main = sandbox.dir("shop");
    repo(&main);
    git(&main, &["worktree", "add", "-q", text(&sandbox.0.join("shop-feature")), "-b", "feature"]);
    let first = resolver.resolve(&main).expect("main");
    let main_ws = store.workspace(&first.workspace_id).expect("query").expect("exists");
    assert_eq!(main_ws.git_common_dir.as_deref(), Some(text(&main.join(".git"))));
    let worktree = resolver.resolve(&sandbox.0.join("shop-feature")).expect("worktree");
    assert_eq!((worktree.located, worktree.project_id.as_str()), (Located::Sibling, first.project_id.as_str()));
    assert!(store.workspace(&worktree.workspace_id).expect("query").expect("exists").git_worktree);
    let fingerprints = store
        .projects_by_fingerprints(&[jk_store::Fingerprint { kind: "remote".into(), value: "github.com/acme/shop".into(), weak: false }])
        .expect("fingerprints");
    assert_eq!(fingerprints.len(), 1);
}

#[test]
fn clones_match_by_fingerprint_and_rebind_when_the_original_is_gone() {
    if !git_available() {
        return;
    }
    let sandbox = Sandbox::new("clone");
    let store = Store::open_in_memory().expect("store");
    let resolver = Resolver::new(&store, &NoApps);
    let original = sandbox.dir("shop");
    repo(&original);
    let first = resolver.resolve(&original).expect("original");
    git(&sandbox.0, &["clone", "-q", text(&original), "shop-copy"]);
    let copy = resolver.resolve(&sandbox.0.join("shop-copy")).expect("clone");
    assert_eq!((copy.located, copy.project_id.as_str(), copy.newly_created), (Located::Fingerprint, first.project_id.as_str(), true));
    std::fs::remove_dir_all(sandbox.0.join("shop-copy")).expect("remove copy");
    store.mark_workspace_missing(&copy.workspace_id).expect("forget copy");
    let elsewhere = sandbox.dir("restored");
    git(&elsewhere, &["clone", "-q", text(&original), "shop"]);
    std::fs::remove_dir_all(&original).expect("remove original");
    let rebound = resolver.resolve(&elsewhere.join("shop")).expect("fresh clone");
    assert_eq!((rebound.located, rebound.workspace_id.as_str()), (Located::Rebound, first.workspace_id.as_str()));
    assert_eq!(store.workspace(&first.workspace_id).expect("query").expect("exists").path, text(&elsewhere.join("shop")));
}

#[test]
fn shared_fingerprints_across_projects_are_ambiguous() {
    if !git_available() {
        return;
    }
    let sandbox = Sandbox::new("ambiguous");
    let store = Store::open_in_memory().expect("store");
    let resolver = Resolver::new(&store, &NoApps);
    let original = sandbox.dir("shop");
    repo(&original);
    let first = resolver.resolve(&original).expect("original");
    let impostor = store.create_project("impostor").expect("project");
    for fingerprint in jk_project::git::fingerprints(&original) {
        store.add_fingerprint(&impostor.id, &fingerprint.kind, &fingerprint.value, fingerprint.weak).expect("fingerprint");
    }
    git(&sandbox.0, &["clone", "-q", text(&original), "shop-copy"]);
    let copy = resolver.resolve(&sandbox.0.join("shop-copy")).expect("clone");
    assert_eq!(copy.located, Located::Ambiguous);
    assert_eq!(copy.unresolved, ["ambiguous-fingerprint"]);
    assert!(copy.project_id != first.project_id && copy.project_id != impostor.id);
}

#[test]
fn workspace_root_climbs_to_the_git_toplevel() {
    if !git_available() {
        return;
    }
    let sandbox = Sandbox::new("root");
    let top = sandbox.dir("app");
    git(&top, &["init", "-q"]);
    assert_eq!(workspace_root(&sandbox.dir("app/src/deep")), top);
    let plain = sandbox.dir("plain/nested");
    assert_eq!(workspace_root(&plain), plain);
}
