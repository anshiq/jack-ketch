#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use jk_credentials::KeySource;
use jk_engine::{ApplyConfig, Engine, EngineOptions, LAYER_PROJECT, LAYER_WORKSPACE, RunOrigin};
use jk_proto::api::{SaveRunRequest, StartRequest, WaitForExitRequest, WaitForLogRequest};
use jk_secrets::Key;
use jk_store::{EventQuery, NewProcess, NewRevision, NewWorkspace, Store};

const PARENT_ENV: &str = "[runtime]\nshell_env = \"parent\"\n";

struct Fixture {
    root: PathBuf,
    engine: Engine,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn fixture(name: &str) -> Fixture {
    let root = std::env::temp_dir().join(format!("jk-engine-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let root = std::fs::canonicalize(&root).expect("canonical");
    let store = Arc::new(Store::open_in_memory().expect("store"));
    let keys: Arc<dyn KeySource> = Arc::new(Key::from_bytes([3; 32]));
    let engine = Engine::new(store, EngineOptions { data_dir: root.join(".data"), version: "test".into(), keys: Some(keys) });
    Fixture { root, engine }
}

impl Fixture {
    fn project(&self, name: &str, files: &[(&str, &str)]) -> (String, String, PathBuf) {
        let dir = self.root.join(name);
        for (file, contents) in files {
            let path = dir.join(file);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, contents).expect("write");
        }
        std::fs::create_dir_all(&dir).expect("mkdir");
        let store = self.engine.store();
        let project = store.create_project(name).expect("project");
        let path = dir.display().to_string();
        let workspace = store
            .create_workspace(&NewWorkspace {
                project_id: &project.id,
                path: &path,
                dev: 0,
                ino: 0,
                git_common_dir: None,
                git_worktree: false,
                branch_hint: None,
            })
            .expect("workspace");
        self.put(&project.id, LAYER_WORKSPACE, &workspace.id, PARENT_ENV);
        (project.id, workspace.id, dir)
    }

    fn put(&self, project_id: &str, layer: &str, workspace_id: &str, text: &str) {
        let revision = NewRevision {
            project_id,
            layer,
            content: text,
            sha256: "x",
            valid: true,
            errors: None,
            source: "test",
            session_id: None,
            message: None,
        };
        self.engine.store().put_config(&revision, workspace_id).expect("put config");
    }

    fn config(&self, project_id: &str) -> String {
        self.engine.store().config(project_id, LAYER_PROJECT, "").expect("config").map(|c| c.content).unwrap_or_default()
    }

    fn record(&self, workspace_id: &str, process_id: &str, origin: &RunOrigin, lifetime: &str, session: Option<&str>) {
        let json = origin.to_json();
        self.engine
            .store()
            .create_process(&NewProcess {
                id: process_id,
                workspace_id,
                app: Some(origin.app.as_str()).filter(|a| !a.is_empty()),
                spec_json: &json,
                lifetime: Some(lifetime),
                restart_policy: "never",
                started_by: session,
                config_rev: None,
            })
            .expect("process row");
    }

    fn events(&self, workspace_id: &str, kind: &str) -> usize {
        self.engine
            .store()
            .query_events(&EventQuery {
                workspace_id: Some(workspace_id.into()),
                kinds: vec![kind.into()],
                limit: 100,
                ..EventQuery::default()
            })
            .expect("events")
            .len()
    }
}

async fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !check() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn exit_request(id: &str) -> WaitForExitRequest {
    WaitForExitRequest { process_id: id.into(), timeout_ms: 15_000 }
}

#[tokio::test]
async fn detected_apps_are_written_synced_and_proposed() {
    let f = fixture("sync");
    let (project, workspace, dir) = f.project("shop", &[("Makefile", "dev:\n\techo dev\n")]);
    let (ws, runtime) = f.engine.runtime_for(&workspace).await.expect("runtime");
    assert_eq!(f.config(&project), "[apps.shop]\ntype = \"generic\"\ncommand = [\"make\", \"dev\"]\n");
    assert_eq!(runtime.apps().apps.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["shop"]);
    let sync = f.engine.store().config_sync(&project).expect("sync");
    assert!(sync.auto_apps_json.contains("\"shop\":\"v2:"), "{}", sync.auto_apps_json);
    std::fs::write(dir.join("Procfile"), "worker: node w.js\n").expect("procfile");
    f.engine.unload(&workspace).await;
    let (_, runtime) = f.engine.runtime_for(&workspace).await.expect("reload");
    assert_eq!(runtime.apps().apps.len(), 2, "{}", f.config(&project));
    let edited = f.config(&project).replace("[\"node\", \"w.js\"]", "[\"node\", \"--inspect\", \"w.js\"]");
    f.put(&project, LAYER_PROJECT, "", &edited);
    std::fs::write(dir.join("Procfile"), "worker: node worker.js\n").expect("procfile");
    f.engine.unload(&workspace).await;
    f.engine.runtime_for(&workspace).await.expect("reload");
    let proposal = f.engine.store().config_sync(&project).expect("sync").proposal_json.expect("proposal");
    assert!(proposal.contains("detected command differs from your edited app"), "{proposal}");
    assert!(f.config(&project).contains("--inspect"));
    drop(ws);
    f.engine.close().await;
}

#[tokio::test]
async fn stored_yaml_is_converted_once() {
    let f = fixture("yaml");
    let (project, _, _) = f.project("legacy", &[]);
    f.put(&project, LAYER_PROJECT, "", "version: 3\napps:\n  api:\n    command: [npm, run, dev]\n    env:\n      - PORT=4000\n");
    let (converted, failures) = f.engine.convert_stored_configs();
    assert_eq!((converted, failures.len()), (1, 0));
    assert!(f.config(&project).contains("[apps.api]"), "{}", f.config(&project));
    assert_eq!(f.engine.convert_stored_configs().0, 0);
    let revisions = f.engine.store().revisions(&project, Some(LAYER_PROJECT), 5).expect("revisions");
    assert_eq!(revisions[0].source, "migrate");
    f.engine.close().await;
}

#[tokio::test]
async fn apply_config_restarts_affected_processes_and_ports_are_stable() {
    let f = fixture("apply");
    let (project, workspace, _) = f.project("api", &[]);
    let config = "[apps.api]\ncommand = [\"/bin/sh\", \"-c\", \"echo port=$PORT; sleep 30\"]\nenv = { PORT = \"${port:http}\" }\n[apps.api.ports.http]\ndefault = 0\n";
    f.engine
        .apply_config(&ApplyConfig {
            project_id: &project,
            layer: LAYER_PROJECT,
            workspace_id: "",
            text: config,
            source: "test",
            session_id: None,
            message: "",
            restart_affected: false,
        })
        .await
        .expect("apply");
    let (_, runtime) = f.engine.runtime_for(&workspace).await.expect("runtime");
    let started = runtime.start(StartRequest { app: "api".into(), ..StartRequest::default() }, false).await.expect("start");
    f.record(&workspace, &started.process_id, &RunOrigin { app: "api".into(), ..RunOrigin::default() }, "persistent", None);
    let seen = runtime
        .wait_for_log(&WaitForLogRequest {
            process_id: started.process_id.clone(),
            contains: "port=".into(),
            timeout_ms: 10_000,
            ..WaitForLogRequest::default()
        })
        .await
        .expect("wait");
    let line = seen.entry.expect("entry").line;
    let port: u16 = line.trim_start_matches("port=").parse().expect("allocated port");
    assert!(port > 0);
    let declared = f.engine.declared_ports();
    assert_eq!((declared.len(), declared[0].port, declared[0].app.as_str()), (1, port, "api"));
    let changed = config.replace("sleep 30", "sleep 31");
    let (revision, restarted) = f
        .engine
        .apply_config(&ApplyConfig {
            project_id: &project,
            layer: LAYER_PROJECT,
            workspace_id: "",
            text: &changed,
            source: "test",
            session_id: None,
            message: "",
            restart_affected: true,
        })
        .await
        .expect("apply");
    assert!(revision > 0);
    assert_eq!(restarted, std::slice::from_ref(&started.process_id));
    let after = runtime
        .wait_for_log(&WaitForLogRequest {
            process_id: started.process_id.clone(),
            contains: format!("port={port}"),
            since: "instance".into(),
            timeout_ms: 10_000,
            ..WaitForLogRequest::default()
        })
        .await
        .expect("same port");
    assert!(after.matched);
    assert!(
        f.engine
            .apply_config(&ApplyConfig {
                project_id: &project,
                layer: LAYER_PROJECT,
                workspace_id: "",
                text: "[apps.x]\nbogus = 1\n",
                source: "test",
                session_id: None,
                message: "",
                restart_affected: false
            })
            .await
            .is_err()
    );
    eventually("forwarded events", || f.events(&workspace, "process.started") >= 2).await;
    f.engine.close().await;
}

#[tokio::test]
async fn successful_runs_are_suggested_and_saved() {
    let f = fixture("save");
    let (project, workspace, dir) = f.project("tools", &[]);
    std::fs::create_dir_all(dir.join("web")).expect("web");
    let (_, runtime) = f.engine.runtime_for(&workspace).await.expect("runtime");
    let request = StartRequest {
        command: "/bin/sh".into(),
        args: vec!["-c".into(), "echo built".into()],
        workdir: dir.join("web").display().to_string(),
        env: vec!["MODE=ci".into()],
        ..StartRequest::default()
    };
    let started = runtime.start(request.clone(), false).await.expect("start");
    let origin = RunOrigin {
        command: vec!["./build.sh".into()],
        workdir: request.workdir.clone(),
        env: request.env.clone(),
        ..RunOrigin::default()
    };
    f.record(&workspace, &started.process_id, &origin, "persistent", None);
    runtime.wait_for_exit(&exit_request(&started.process_id)).await.expect("exit");
    let suggestion = f.engine.save_suggestion(&workspace, &started.process_id).await.expect("suggest").expect("suggestion");
    assert_eq!(
        (suggestion.app.as_str(), suggestion.mode.as_str(), suggestion.new_app, suggestion.kind.as_str()),
        ("web", "run", true, "task")
    );
    assert!(suggestion.toml.contains("[apps.web.modes.run]"), "{}", suggestion.toml);
    let saved = f
        .engine
        .save_run(&workspace, &SaveRunRequest { process_id: started.process_id.clone(), ..SaveRunRequest::default() }, None)
        .await
        .expect("save");
    assert!(saved.saved && saved.new_app && saved.revision > 0, "{saved:?}");
    assert_eq!(saved.start_with, "start_process(app=\"web\", mode=\"run\")");
    let config = jk_config::parse(&f.config(&project)).expect("valid");
    assert_eq!(config.apps["web"].default_mode.as_deref(), Some("run"));
    assert!(f.engine.save_suggestion(&workspace, &started.process_id).await.expect("again").is_none());
    let again = runtime.start(request, false).await.expect("start");
    f.record(&workspace, &again.process_id, &origin, "persistent", None);
    runtime.wait_for_exit(&exit_request(&again.process_id)).await.expect("exit");
    assert!(f.engine.save_suggestion(&workspace, &again.process_id).await.expect("matched").is_none());
    let other = runtime
        .start(StartRequest { command: "/bin/sh".into(), args: vec!["-c".into(), "true".into()], ..StartRequest::default() }, false)
        .await
        .expect("start");
    f.record(&workspace, &other.process_id, &RunOrigin { command: vec!["pytest".into()], ..RunOrigin::default() }, "persistent", None);
    runtime.wait_for_exit(&exit_request(&other.process_id)).await.expect("exit");
    let dismissed = f
        .engine
        .save_run(
            &workspace,
            &SaveRunRequest { process_id: other.process_id.clone(), action: "dismiss".into(), ..SaveRunRequest::default() },
            None,
        )
        .await
        .expect("dismiss");
    assert!(dismissed.dismissed);
    assert!(f.engine.save_suggestion(&workspace, &other.process_id).await.expect("dismissed").is_none());
    f.engine.close().await;
}

#[tokio::test]
async fn watched_files_restart_their_app() {
    let f = fixture("watch");
    let (project, workspace, dir) = f.project("svc", &[("src/main.txt", "v1")]);
    f.put(
        &project,
        LAYER_PROJECT,
        "",
        "[apps.svc]\ncommand = [\"/bin/sh\", \"-c\", \"echo up; sleep 30\"]\nwatch = { paths = [\"src\"], debounce = \"100ms\" }\n",
    );
    let (ws, runtime) = f.engine.runtime_for(&workspace).await.expect("runtime");
    let started = runtime.start(StartRequest { app: "svc".into(), ..StartRequest::default() }, false).await.expect("start");
    eventually("watcher", || !ws.watched_dirs().is_empty()).await;
    std::fs::write(dir.join("src/ignored.log"), "x").expect("log");
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(runtime.status(&started.process_id).expect("status").restarts, 0);
    std::fs::write(dir.join("src/main.txt"), "v2").expect("edit");
    eventually("restart after edit", || runtime.status(&started.process_id).is_ok_and(|s| s.restarts == 1)).await;
    eventually("auto restart event", || f.events(&workspace, "process.auto_restarted") == 1).await;
    f.engine.close().await;
}

#[tokio::test]
async fn sessions_stale_rows_and_duplicates() {
    let f = fixture("sessions");
    let store = f.engine.store();
    let (_, workspace, _) = f.project("a", &[]);
    let (_, other, _) = f.project("b", &[]);
    store.create_session("sess_old", "mcp", None, None, None).expect("session");
    assert_eq!(f.engine.close_stale_sessions(), 1);
    store
        .create_process(&NewProcess {
            id: "p_dead",
            workspace_id: &workspace,
            app: None,
            spec_json: "{}",
            lifetime: None,
            restart_policy: "never",
            started_by: None,
            config_rev: None,
        })
        .expect("row");
    store.create_instance("p_dead", Some(i64::from(i32::MAX - 7)), None, "running").expect("instance");
    assert_eq!(f.engine.close_stale_instances(), 1);
    assert!(store.live_instances().expect("live").is_empty());
    let (_, runtime) = f.engine.runtime_for(&workspace).await.expect("runtime");
    let (_, second) = f.engine.runtime_for(&other).await.expect("runtime");
    let sleeper = StartRequest {
        command: "/bin/sh".into(),
        args: vec!["-c".into(), "sleep 30".into()],
        workdir: f.root.display().to_string(),
        ..StartRequest::default()
    };
    let first = runtime.start(sleeper.clone(), false).await.expect("start");
    let blocked = second.start(sleeper.clone(), false).await.expect_err("duplicate");
    assert!(blocked.to_string().starts_with("failed_precondition: /bin/sh is already running in project a"), "{blocked}");
    second.start(sleeper, true).await.expect("forced");
    let session = f.engine.sessions().register(jk_engine::SessionKind::Mcp, "claude-code", None, &workspace);
    store.create_session(&session.id, "mcp", Some("claude-code"), None, Some(&workspace)).expect("session row");
    f.record(&workspace, &first.process_id, &RunOrigin::default(), "session", Some(&session.id));
    f.engine.expire_session_processes(&session.id).await;
    eventually("session process stopped", || runtime.status(&first.process_id).is_ok_and(|s| s.status == "stopped")).await;
    f.engine.close().await;
}

#[tokio::test]
async fn nested_projects_merge_into_their_parent() {
    let f = fixture("nested");
    let (parent, _, parent_dir) = f.project("mono", &[]);
    f.put(&parent, LAYER_PROJECT, "", "[apps.web]\nworkdir = \"web\"\ncommand = [\"npm\", \"run\", \"dev\"]\n");
    let child_dir = parent_dir.join("web");
    std::fs::create_dir_all(&child_dir).expect("child");
    let store = f.engine.store();
    let child = store.create_project("web").expect("child project").id;
    let path = child_dir.display().to_string();
    let child_ws = store
        .create_workspace(&NewWorkspace {
            project_id: &child,
            path: &path,
            dev: 0,
            ino: 0,
            git_common_dir: None,
            git_worktree: false,
            branch_hint: None,
        })
        .expect("ws")
        .id;
    f.put(
        &child,
        LAYER_PROJECT,
        "",
        "[apps.web]\ncommand = [\"npm\", \"run\", \"dev\"]\ndescription = \"frontend\"\n[apps.storybook]\ncommand = [\"npm\", \"run\", \"storybook\"]\n",
    );
    let nested = f.engine.nested_projects().expect("nested");
    assert_eq!(nested.len(), 1);
    assert_eq!(
        nested[0].apps.iter().map(|a| (a.name.as_str(), a.status.as_str())).collect::<Vec<_>>(),
        [("storybook", "unique"), ("web", "duplicate")]
    );
    let preview = f.engine.preview_nested_merge(&child, &parent).expect("preview");
    assert!(preview.toml.contains("[apps.storybook]") && preview.toml.contains("workdir = \"web\""), "{}", preview.toml);
    let merged = f.engine.merge_nested_project(&child, &parent, None).await.expect("merge");
    assert!(merged.applied && merged.revision > 0);
    let config = jk_config::parse(&f.config(&parent)).expect("valid");
    assert_eq!(config.apps["web"].description.as_deref(), Some("frontend"));
    assert_eq!(config.apps["storybook"].workdir(), "web");
    assert!(store.project(&child).expect("lookup").is_none_or(|p| p.deleted_at.is_some()));
    assert!(store.workspace(&child_ws).expect("lookup").is_none_or(|w| w.missing_since.is_some()));
    f.engine.close().await;
}

#[tokio::test]
async fn alerts_fire_once_per_process() {
    let f = fixture("alerts");
    let (project, workspace, _) = f.project("alerting", &[]);
    f.put(&project, LAYER_PROJECT, "", "[[alerts]]\npattern = \"OutOfMemory\"\nmessage = \"memory\"\n\n[apps.app]\ncommand = [\"/bin/sh\", \"-c\", \"echo OutOfMemory; echo OutOfMemory; sleep 30\"]\n");
    let (_, runtime) = f.engine.runtime_for(&workspace).await.expect("runtime");
    runtime.start(StartRequest { app: "app".into(), ..StartRequest::default() }, false).await.expect("start");
    eventually("alert event", || f.events(&workspace, "logs.alert") == 1).await;
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert_eq!(f.events(&workspace, "logs.alert"), 1);
    f.engine.close().await;
}

#[test]
fn paths_used_by_tests_exist() {
    assert!(Path::new("/bin/sh").exists());
}
