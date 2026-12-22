use std::collections::HashMap;

use jk_store::{
    Change, CredentialRow, EventQuery, Fingerprint, NewAudit, NewEvent, NewProcess, NewRevision, NewWorkspace, Store, StoreError,
};

fn store() -> Store {
    Store::open_in_memory().expect("in-memory store")
}

fn workspace(store: &Store, project: &str, path: &str) -> jk_store::Workspace {
    store.create_workspace(&NewWorkspace { project_id: project, path, ..NewWorkspace::default() }).expect("workspace")
}

fn fingerprint(kind: &str, value: &str) -> Fingerprint {
    Fingerprint { kind: kind.into(), value: value.into(), weak: false }
}

#[test]
fn migrations_are_idempotent_on_reopen() {
    let dir = std::env::temp_dir().join(format!("jk-store-migrate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("nested").join("state.db");
    {
        let store = Store::open(&path).expect("creates");
        assert_eq!(store.schema_version().expect("version"), 5);
        store.create_project("kept").expect("project");
    }
    let store = Store::open(&path).expect("reopens");
    assert_eq!(store.schema_version().expect("version"), 5);
    assert_eq!(store.projects().expect("projects").len(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path.parent().expect("parent")).expect("meta").permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
    drop(store);
    std::fs::remove_dir_all(dir).expect("cleanup");
}

#[test]
fn project_lifecycle() {
    let store = store();
    let unnamed = store.create_project("").expect("unnamed");
    assert_eq!(unnamed.name, unnamed.id);
    let project = store.create_project("shop").expect("project");
    assert_eq!(store.project_by_name("shop").expect("query").map(|p| p.id), Some(project.id.clone()));
    store.rename_project(&project.id, "store").expect("rename");
    assert_eq!(store.project(&project.id).expect("query").expect("exists").name, "store");
    store.forget_project(&project.id).expect("forget");
    assert!(store.project_by_name("store").expect("query").is_none());
    assert!(store.project(&project.id).expect("query").expect("still readable").deleted_at.is_some());
    assert_eq!(store.projects().expect("list").len(), 1);
}

#[test]
fn workspace_resolution_ignores_missing_and_forgotten() {
    let store = store();
    let project = store.create_project("app").expect("project");
    let ws = workspace(&store, &project.id, "/src/app");
    assert_eq!(store.workspace_at_path("/src/app").expect("query").map(|w| w.id), Some(ws.id.clone()));
    store.mark_workspace_missing(&ws.id).expect("missing");
    assert!(store.workspace_at_path("/src/app").expect("query").is_none());
    assert_eq!(store.missing_workspace_ids().expect("gc"), std::slice::from_ref(&ws.id));
    let replacement = workspace(&store, &project.id, "/src/app");
    assert_ne!(replacement.id, ws.id);
    assert!(store.workspace(&ws.id).expect("query").expect("retired").path.starts_with("/src/app#stale:"));
    store.update_workspace_path(&replacement.id, "/src/moved", 1, 2, Some("/src/moved/.git")).expect("moved");
    assert_eq!(store.workspace_by_dev_ino(1, 2).expect("query").map(|w| w.path), Some("/src/moved".into()));
    assert_eq!(store.workspaces_by_git_common("/src/moved/.git").expect("query").len(), 1);
    assert!(store.workspaces_by_git_common("").expect("query").is_empty());
}

#[test]
fn duplicate_live_workspace_paths_conflict() {
    let store = store();
    let project = store.create_project("app").expect("project");
    workspace(&store, &project.id, "/src/app");
    let err = store.create_workspace(&NewWorkspace { project_id: &project.id, path: "/src/app", ..NewWorkspace::default() });
    assert!(matches!(err, Err(StoreError::Sqlite { .. })));
}

#[test]
fn large_device_numbers_round_trip() {
    let store = store();
    let project = store.create_project("app").expect("project");
    let created = store
        .create_workspace(&NewWorkspace {
            project_id: &project.id,
            path: "/big",
            dev: u64::MAX - 1,
            ino: 1 << 63,
            ..NewWorkspace::default()
        })
        .expect("workspace");
    let found = store.workspace(&created.id).expect("query").expect("exists");
    assert_eq!((found.dev, found.ino), (u64::MAX - 1, 1 << 63));
}

#[test]
fn fingerprint_matching_rules() {
    let store = store();
    let a = store.create_project("a").expect("project");
    let b = store.create_project("b").expect("project");
    let c = store.create_project("c").expect("project");
    store.add_fingerprint(&a.id, "root_commit", "r1", false).expect("fp");
    store.add_fingerprint(&a.id, "remote", "github.com/x/a", false).expect("fp");
    store.add_fingerprint(&b.id, "root_commit", "r1", false).expect("fp");
    store.add_fingerprint(&c.id, "remote", "github.com/x/c", false).expect("fp");
    let ids = |fps: &[Fingerprint]| {
        let mut ids: Vec<String> = store.projects_by_fingerprints(fps).expect("match").into_iter().map(|p| p.name).collect();
        ids.sort();
        ids
    };
    assert_eq!(ids(&[fingerprint("root_commit", "r1")]), ["a", "b"]);
    assert_eq!(ids(&[fingerprint("root_commit", "r1"), fingerprint("remote", "github.com/x/a")]), ["a", "b"]);
    assert_eq!(ids(&[fingerprint("root_commit", "r1"), fingerprint("remote", "github.com/other")]), ["b"]);
    assert_eq!(ids(&[fingerprint("remote", "github.com/x/c")]), ["c"]);
    assert!(ids(&[]).is_empty());
    store.forget_project(&b.id).expect("forget");
    assert_eq!(ids(&[fingerprint("root_commit", "r1")]), ["a"]);
}

#[test]
fn sessions_and_change_feed() {
    let store = store();
    let mut changes = store.watch();
    store.create_session("s1", "mcp", Some("claude-code"), Some(10), None).expect("create");
    store.heartbeat_session("s1").expect("heartbeat");
    store.update_session("s1", Some("cursor"), Some("1.0"), None).expect("update");
    assert_eq!(store.open_sessions(None).expect("open")[0].harness.as_deref(), Some("cursor"));
    store.close_session("s1").expect("close");
    assert!(store.open_sessions(None).expect("open").is_empty());
    let mut seen = Vec::new();
    while let Ok(change) = changes.try_recv() {
        seen.push(change);
    }
    assert_eq!(seen.len(), 4);
    assert_eq!(seen.last(), Some(&Change::Session { session_id: "s1".into(), closed: true }));
}

#[test]
fn processes_and_instances() {
    let store = store();
    let project = store.create_project("app").expect("project");
    let ws = workspace(&store, &project.id, "/app");
    store.create_session("s1", "mcp", None, None, Some(&ws.id)).expect("session");
    let row = store
        .create_process(&NewProcess {
            id: "proc_1",
            workspace_id: &ws.id,
            app: Some(""),
            spec_json: "{}",
            lifetime: None,
            restart_policy: "never",
            started_by: Some("s1"),
            config_rev: None,
        })
        .expect("process");
    assert_eq!((row.lifetime.as_str(), row.app.as_deref()), ("persistent", None));
    store
        .create_process(&NewProcess {
            id: "proc_2",
            workspace_id: &ws.id,
            spec_json: "{}",
            lifetime: Some("session"),
            restart_policy: "always",
            started_by: Some("s1"),
            ..NewProcess::default()
        })
        .expect("session process");
    assert_eq!(store.processes(&ws.id).expect("list").len(), 2);
    assert_eq!(store.session_processes("s1").expect("list").iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["proc_2"]);
    store.update_process_origin("proc_1", Some("api"), r#"{"command":"x"}"#).expect("origin");
    assert_eq!(store.process("proc_1").expect("query").expect("exists").app.as_deref(), Some("api"));
    let instance = store.create_instance("proc_1", Some(99), Some(99), "running").expect("instance");
    assert!(instance.id.starts_with("run_"));
    assert_eq!(store.live_instances().expect("live").len(), 1);
    store.mark_instance_exited(&instance.id, "daemon restart").expect("exited");
    assert!(store.live_instances().expect("live").is_empty());
    store.remove_process("proc_1").expect("remove");
    assert!(store.process("proc_1").expect("query").is_none());
}

#[test]
fn events_query_filters_and_prune() {
    let store = store();
    let mut changes = store.watch();
    for (ts, kind, process) in [(10, "process.started", "p1"), (20, "process.exited", "p1"), (30, "process.started", "p2")] {
        store
            .append_event(&NewEvent {
                ts,
                kind,
                workspace_id: Some("ws"),
                process_id: Some(process),
                payload: Some(""),
                ..NewEvent::default()
            })
            .expect("event");
    }
    assert!(matches!(changes.try_recv(), Ok(Change::Event(row)) if row.payload.is_none() && row.ts == 10));
    let all = store.query_events(&EventQuery::default()).expect("all");
    assert_eq!(all.len(), 3);
    let p1 = store.query_events(&EventQuery { process_id: Some("p1".into()), ..EventQuery::default() }).expect("p1");
    assert_eq!(p1.len(), 2);
    let started = store
        .query_events(&EventQuery { kinds: vec!["process.started".into()], descending: true, ..EventQuery::default() })
        .expect("started");
    assert_eq!(started.iter().map(|e| e.ts).collect::<Vec<_>>(), [30, 10]);
    let window = store.query_events(&EventQuery { since: all[0].id, before: Some(all[2].id), ..EventQuery::default() }).expect("window");
    assert_eq!(window.len(), 1);
    assert_eq!(store.latest_event_id().expect("latest"), all[2].id);
    assert_eq!(store.prune_events(25).expect("prune"), 2);
    assert_eq!(store.query_events(&EventQuery::default()).expect("left").len(), 1);
}

#[test]
fn audit_trail() {
    let store = store();
    for (workspace, action) in [("w1", "Start"), ("w2", "Stop"), ("w1", "Restart")] {
        store
            .append_audit(&NewAudit { workspace_id: Some(workspace), action, result: "ok", duration_ms: 3, ..NewAudit::default() })
            .expect("audit");
    }
    let w1 = store.audit(Some("w1"), 0).expect("w1");
    assert_eq!(w1.iter().map(|a| a.action.as_str()).collect::<Vec<_>>(), ["Restart", "Start"]);
    let after = store.audit_after(None, w1[1].id, 0).expect("after");
    assert_eq!(after.len(), 2);
    assert_eq!(store.latest_audit_id().expect("latest"), 3);
    assert_eq!(store.prune_audit(i64::MAX).expect("prune"), 3);
}

#[test]
fn config_layers_revisions_and_sync() {
    let store = store();
    let project = store.create_project("app").expect("project");
    let mut changes = store.watch();
    let new = |layer: &'static str, content: &'static str| NewRevision {
        project_id: &project.id,
        layer,
        content,
        sha256: "sha",
        valid: true,
        source: "agent",
        ..NewRevision::default()
    };
    let first = store.put_config(&new("project", "a: 1"), "ignored").expect("project layer");
    let second = store.put_config(&new("workspace", "b: 2"), "ws_1").expect("workspace layer");
    let other = store.put_config(&new("anything-else", "c: 3"), "ws_9").expect("normalised to project");
    assert_eq!(
        store.config(&project.id, "project", "").expect("query").map(|c| (c.content, c.active_rev)),
        Some(("c: 3".into(), Some(other)))
    );
    assert_eq!(store.config(&project.id, "workspace", "ws_1").expect("query").map(|c| c.active_rev), Some(Some(second)));
    assert!(store.config(&project.id, "project", "ignored").expect("query").is_none());
    assert_eq!(store.project(&project.id).expect("query").expect("exists").active_rev, Some(other));
    assert_eq!(store.revisions(&project.id, Some("workspace"), 0).expect("revisions").len(), 1);
    assert_eq!(store.revision(first).expect("query").expect("exists").layer, "project");
    assert!(matches!(changes.try_recv(), Ok(Change::Project { .. })));
    let empty = store.config_sync(&project.id).expect("default sync");
    assert_eq!((empty.auto_apps_json.as_str(), empty.proposal_json), ("{}", None));
    store.put_config_sync(&project.id, "sig", "").expect("sync");
    store.set_proposal(&project.id, r#"{"x":1}"#).expect("proposal");
    let sync = store.config_sync(&project.id).expect("sync");
    assert_eq!((sync.run_signature.as_str(), sync.auto_apps_json.as_str()), ("sig", "{}"));
    assert!(sync.proposal_created_at.is_some());
    store.clear_proposal(&project.id).expect("clear");
    assert_eq!(store.config_sync(&project.id).expect("sync").proposal_json, None);
}

#[test]
fn settings_upsert() {
    let store = store();
    assert_eq!(store.setting("k").expect("query"), None);
    store.set_setting("k", "1").expect("set");
    store.set_setting("k", "2").expect("overwrite");
    assert_eq!(store.setting("k").expect("query").as_deref(), Some("2"));
}

fn profile(project: &str, id: &str, name: &str, default: bool) -> CredentialRow {
    CredentialRow {
        id: id.into(),
        project_id: project.into(),
        name: name.into(),
        is_default: default,
        apps_json: r#"["api"]"#.into(),
        fields_json: "[]".into(),
        capture_jar: true,
        ..CredentialRow::default()
    }
}

#[test]
fn credential_profiles() {
    let store = store();
    let project = store.create_project("app").expect("project");
    let mut first = profile(&project.id, "c1", "dev", true);
    store.put_credential(&mut first).expect("put");
    assert!(first.created_at > 0);
    let mut second = profile(&project.id, "c2", "staging", true);
    store.put_credential(&mut second).expect("second default");
    assert_eq!(store.default_credential(&project.id).expect("query").map(|c| c.id), Some("c2".into()));
    assert!(!store.credential("c1").expect("query").expect("exists").is_default);
    let mut clash = profile(&project.id, "c3", "dev", false);
    assert!(matches!(store.put_credential(&mut clash), Err(StoreError::Conflict(_))));
    store.update_credential_state("c1", "[1]", "[2]", "boom", true).expect("state");
    let updated = store.credential_by_name(&project.id, "dev").expect("query").expect("exists");
    assert_eq!((updated.fields_json.as_str(), updated.last_error.as_str()), ("[1]", "boom"));
    assert!(updated.last_refresh_at.is_some());
    store.touch_credential("c1").expect("touch");
    assert!(store.credential("c1").expect("query").expect("exists").last_used_at.is_some());
    assert_eq!(store.credentials(&project.id).expect("list").iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["staging", "dev"]);
    store.delete_credential("c1").expect("delete");
    assert!(matches!(store.delete_credential("c1"), Err(StoreError::NotFound(_))));
}

#[test]
fn moving_credentials_between_projects() {
    let store = store();
    let from = store.create_project("from").expect("project");
    let to = store.create_project("to").expect("project");
    store.put_credential(&mut profile(&from.id, "c1", "dev", true)).expect("put");
    store.put_credential(&mut profile(&from.id, "c2", "shared", false)).expect("put");
    store.put_credential(&mut profile(&to.id, "c3", "shared", true)).expect("put");
    let rename = HashMap::from([("api".to_owned(), "backend".to_owned())]);
    assert_eq!(store.move_credentials(&from.id, &to.id, &rename).expect("move"), (1, 1));
    let moved = store.credential("c1").expect("query").expect("exists");
    assert_eq!(moved.project_id, to.id);
    assert!(!moved.is_default);
    assert_eq!(moved.apps_json, r#"["backend"]"#);
    assert_eq!(store.credential("c2").expect("query").expect("exists").project_id, from.id);
}

#[test]
fn backup_writes_a_consistent_copy() {
    let dir = std::env::temp_dir().join(format!("jk-store-backup-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::open(dir.join("state.db")).expect("store");
    store.create_project("backed-up").expect("project");
    store.backup_to(dir.join("backups").join("it's.db")).expect("backup");
    let copy = Store::open(dir.join("backups").join("it's.db")).expect("open backup");
    assert!(copy.project_by_name("backed-up").expect("query").is_some());
    drop((store, copy));
    std::fs::remove_dir_all(dir).expect("cleanup");
}
