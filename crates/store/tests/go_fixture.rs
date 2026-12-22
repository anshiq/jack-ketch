use std::path::PathBuf;

use jk_store::{EventQuery, Store};

struct Copy(PathBuf);

impl Copy {
    fn of_fixture(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("jk-store-fixture-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let target = dir.join("state.db");
        std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/go-state.db"), &target).expect("copy fixture");
        Self(target)
    }
}

impl Drop for Copy {
    fn drop(&mut self) {
        if let Some(dir) = self.0.parent() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

#[test]
fn opens_a_database_written_by_the_go_daemon_without_migrating() {
    let copy = Copy::of_fixture("version");
    let store = Store::open(&copy.0).expect("opens");
    assert_eq!(store.schema_version().expect("version"), 5);
}

#[test]
fn reads_projects_workspaces_and_fingerprints() {
    let copy = Copy::of_fixture("projects");
    let store = Store::open(&copy.0).expect("opens");
    let project = store.project_by_name("fixture-app").expect("query").expect("project exists");
    assert!(project.id.starts_with("proj_"));
    assert_eq!(project.id.len(), 31);
    assert_eq!(store.projects().expect("list").len(), 2);
    let workspace = store.workspace_at_path("/home/dev/fixture-app").expect("query").expect("workspace");
    assert_eq!(workspace.project_id, project.id);
    assert_eq!((workspace.dev, workspace.ino), (2049, 123_456_789));
    assert_eq!(workspace.git_common_dir.as_deref(), Some("/home/dev/fixture-app/.git"));
    assert_eq!(workspace.branch_hint.as_deref(), Some("main"));
    assert!(workspace.confirmed && !workspace.git_worktree);
    assert_eq!(store.workspace_by_dev_ino(2049, 123_456_789).expect("query").map(|ws| ws.id), Some(workspace.id.clone()));
    let matches = store
        .projects_by_fingerprints(&[jk_store::Fingerprint { kind: "root_commit".into(), value: "abc123".into(), weak: false }])
        .expect("fingerprints");
    assert_eq!(matches.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), [project.id.as_str()]);
}

#[test]
fn reads_sessions_processes_instances_events_and_audit() {
    let copy = Copy::of_fixture("runtime");
    let store = Store::open(&copy.0).expect("opens");
    let sessions = store.open_sessions(None).expect("sessions");
    assert_eq!(sessions.len(), 1);
    assert_eq!((sessions[0].harness.as_deref(), sessions[0].client_pid), (Some("claude-code"), Some(4242)));
    let process = store.process("proc_fixture").expect("query").expect("process");
    assert_eq!(process.app.as_deref(), Some("api"));
    assert_eq!((process.lifetime.as_str(), process.restart_policy.as_str()), ("session", "on-failure"));
    assert_eq!(process.config_rev, Some(3));
    assert_eq!(store.session_processes("sess_fixture").expect("query").len(), 1);
    let live = store.live_instances().expect("instances");
    assert_eq!(live.len(), 1);
    assert_eq!((live[0].pid, live[0].status.as_str()), (Some(31337), "running"));
    let events = store.query_events(&EventQuery { process_id: Some("proc_fixture".into()), ..EventQuery::default() }).expect("events");
    assert_eq!(events.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(), ["process.started", "process.exited"]);
    assert_eq!(events[0].payload.as_deref(), Some(r#"{"pid":31337}"#));
    assert_eq!(events[1].session_id, None);
    let audit = store.audit(None, 10).expect("audit");
    assert_eq!(audit[0].action, "/jackketch.v1.ProcessService/Start");
    assert_eq!(audit[0].duration_ms, Some(12));
}

#[test]
fn reads_configs_revisions_sync_settings_and_credentials() {
    let copy = Copy::of_fixture("config");
    let store = Store::open(&copy.0).expect("opens");
    let project = store.project_by_name("fixture-app").expect("query").expect("project");
    let workspace = store.workspace_at_path("/home/dev/fixture-app").expect("query").expect("workspace");
    let base = store.config(&project.id, "project", "").expect("query").expect("project layer");
    assert!(base.content.contains("command: [npm, run, dev]"));
    let overlay = store.config(&project.id, "workspace", &workspace.id).expect("query").expect("workspace layer");
    assert!(overlay.content.contains("PORT"));
    assert_eq!(store.project(&project.id).expect("query").expect("project").active_rev, overlay.active_rev);
    let revisions = store.revisions(&project.id, None, 10).expect("revisions");
    assert_eq!(revisions.len(), 2);
    assert_eq!(revisions[1].message.as_deref(), Some("initial"));
    let sync = store.config_sync(&project.id).expect("sync");
    assert_eq!((sync.run_signature.as_str(), sync.auto_apps_json.as_str()), ("sig-1", r#"{"api":true}"#));
    assert_eq!(sync.proposal_json.as_deref(), Some(r#"{"apps":{}}"#));
    assert_eq!(store.setting("credential_keystore").expect("setting").as_deref(), Some(r#""file""#));
    let credential = store.default_credential(&project.id).expect("query").expect("default profile");
    assert_eq!((credential.name.as_str(), credential.environment.as_str()), ("staging", "staging"));
    assert!(credential.fields_json.contains("enc:v1:"));
    assert!(credential.capture_jar);
}

#[test]
fn go_database_accepts_new_writes_from_rust() {
    let copy = Copy::of_fixture("writes");
    let store = Store::open(&copy.0).expect("opens");
    let project = store.project_by_name("fixture-app").expect("query").expect("project");
    let workspace = store.workspace_at_path("/home/dev/fixture-app").expect("query").expect("workspace");
    store.create_session("sess_rust", "ui", None, None, Some(&workspace.id)).expect("session");
    store.close_session("sess_fixture").expect("close");
    assert_eq!(store.open_sessions(Some(&workspace.id)).expect("sessions").len(), 1);
    store.touch_project(&project.id).expect("touch");
    drop(store);
    let reopened = Store::open(&copy.0).expect("reopens");
    assert_eq!(reopened.open_sessions(None).expect("sessions")[0].id, "sess_rust");
}
