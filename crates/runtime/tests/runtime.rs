#![cfg(unix)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jk_config::parse;
use jk_proto::api::{
    GetErrorsRequest, GetLogsRequest, OpenShellRequest, ProcessEnvRequest, SetRestartPolicyRequest, SignalProcessRequest, StartRequest,
    SubscribeEventsRequest, WaitForExitRequest, WaitForLogRequest,
};
use jk_runtime::{Auditor, BaseEnv, Error, Loaded, Runtime};
use serde_json::Value;

struct Project {
    dir: PathBuf,
}

impl Project {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("jk-runtime-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        Self { dir: std::fs::canonicalize(&dir).expect("canonical") }
    }

    fn write(&self, file: &str, contents: &str) {
        let path = self.dir.join(file);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, contents).expect("write");
    }

    fn runtime(&self, config: &str) -> Runtime {
        let config = parse(config).expect("valid config");
        let loaded =
            Loaded { apps: config.apps, runtime: config.runtime, project_dir: self.dir.clone(), state_dir: self.dir.join(".state") };
        let base =
            BaseEnv { vars: vec!["PATH=/usr/bin:/bin:/run/current-system/sw/bin".into(), "HOME=/tmp".into()], name: "parent".into() };
        Runtime::with_base_env(loaded, base)
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn sh(script: &str) -> StartRequest {
    StartRequest { command: "/bin/sh".into(), args: vec!["-c".into(), script.into()], ..StartRequest::default() }
}

fn app(name: &str) -> StartRequest {
    StartRequest { app: name.into(), ..StartRequest::default() }
}

async fn exit(runtime: &Runtime, id: &str) -> jk_proto::api::WaitForExitResult {
    runtime.wait_for_exit(&WaitForExitRequest { process_id: id.into(), timeout_ms: 15_000 }).await.expect("wait")
}

fn lines(runtime: &Runtime, id: &str) -> Vec<String> {
    runtime
        .logs(&GetLogsRequest { process_id: id.into(), since: "all".into(), ..GetLogsRequest::default() })
        .expect("logs")
        .entries
        .into_iter()
        .map(|entry| entry.line)
        .collect()
}

const APPS: &str = r#"
[apps.api]
command = ["/bin/sh", "-c", "echo \"port=$PORT mode=$MODE token=$API_TOKEN\"; echo listening ready; sleep 30"]
env = { PORT = "4000" }
env_sources = [{ file = ".env" }, { file = ".env.local", optional = true }]
readiness = ["listening ready"]

[apps.api.modes.prod]
command = ["/bin/sh", "-c", "echo \"prod port=$PORT mode=$MODE\"; sleep 30"]
env = { MODE = "prod" }

[apps.tests]
command = ["/bin/sh", "-c", "echo '--- PASS: TestA (0.00s)'; echo '--- FAIL: TestB (0.00s)'; echo 'FAIL\texample.com/pkg\t0.01s'; exit 1"]

[apps.broken]
command = ["/bin/sh", "-c", "echo 'Error: connect ECONNREFUSED 127.0.0.1:5432' >&2; exit 1"]

[apps.db]
command = ["/bin/sh", "-c", "exec sleep 30 # postgres"]
"#;

#[tokio::test]
async fn app_start_layers_env_and_reports_readiness() {
    let project = Project::new("env");
    project.write(".env", "API_TOKEN=sk_live_abc\nPORT=3000\n");
    let runtime = project.runtime(APPS);
    let started = runtime.start(app("api"), false).await.expect("start");
    assert_eq!(
        (started.app.as_str(), started.mode.as_str(), started.readiness.as_slice()),
        ("api", "", ["listening ready".to_owned()].as_slice())
    );
    let ready = runtime
        .wait_for_log(&WaitForLogRequest {
            process_id: started.process_id.clone(),
            ready: true,
            timeout_ms: 10_000,
            ..WaitForLogRequest::default()
        })
        .await
        .expect("wait");
    assert!(ready.matched, "{ready:?}");
    assert_eq!(ready.entry.expect("entry").line, "listening ready");
    assert_eq!(lines(&runtime, &started.process_id)[0], "port=3000 mode= token=sk_live_abc");
    let env =
        runtime.process_env(&ProcessEnvRequest { process_id: started.process_id.clone(), ..ProcessEnvRequest::default() }).expect("env");
    assert!(env.env.contains(&"API_TOKEN=***".to_owned()), "{:?}", env.env);
    assert!(env.redacted >= 1);
    assert_eq!(env.source["PORT"], "file:.env");
    assert_eq!(env.source["API_TOKEN"], "file:.env");
    assert_eq!(env.source["HOME"], "parent");
    assert_eq!(runtime.env_files(&started.process_id), [".env"]);
    let outcome = runtime.outcome(&started.process_id).expect("outcome");
    assert!(outcome.success && outcome.ready && outcome.has_readiness, "{outcome:?}");
    runtime.restart(&started.process_id).await.expect("restart");
    let again = runtime
        .wait_for_log(&WaitForLogRequest {
            process_id: started.process_id.clone(),
            contains: "port=3000".into(),
            timeout_ms: 10_000,
            ..WaitForLogRequest::default()
        })
        .await
        .expect("wait after restart");
    assert!(again.matched);
    assert_eq!(runtime.status(&started.process_id).expect("status").restarts, 1);
    runtime.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn modes_and_missing_env_files() {
    let project = Project::new("modes");
    let runtime = project.runtime(APPS);
    let err = runtime.start(app("api"), false).await.expect_err("missing .env");
    assert!(err.to_string().starts_with("app \"api\": env file .env not found"), "{err}");
    project.write(".env", "PORT=1\n");
    let prod =
        runtime.start(StartRequest { app: "api".into(), mode: "prod".into(), ..StartRequest::default() }, false).await.expect("prod");
    assert_eq!(prod.mode, "prod");
    let seen = runtime
        .wait_for_log(&WaitForLogRequest {
            process_id: prod.process_id.clone(),
            contains: "prod".into(),
            timeout_ms: 10_000,
            ..WaitForLogRequest::default()
        })
        .await
        .expect("wait");
    assert_eq!(seen.entry.expect("entry").line, "prod port=1 mode=prod");
    let unknown = runtime
        .start(StartRequest { app: "api".into(), mode: "staging".into(), ..StartRequest::default() }, false)
        .await
        .expect_err("mode");
    assert_eq!(unknown.to_string(), "app \"api\" has no mode \"staging\" (modes: prod)");
    let missing = runtime.start(app("ghost"), false).await.expect_err("app");
    assert_eq!(missing.to_string(), "unknown app \"ghost\" (configured apps: api, broken, db, tests)");
    assert!(runtime.start(StartRequest::default(), false).await.is_err());
    runtime.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn wait_for_exit_summarizes_tests_and_diagnoses_failures() {
    let project = Project::new("tests");
    let runtime = project.runtime(APPS);
    let tests = runtime.start(app("tests"), false).await.expect("start");
    let done = exit(&runtime, &tests.process_id).await;
    assert_eq!(done.exit_code, Some(1));
    let summary = done.tests.expect("summary");
    assert_eq!(
        (summary.framework.as_str(), summary.passed, summary.failed, summary.failures.as_slice()),
        ("go", 1, 1, ["TestB".to_owned()].as_slice())
    );
    let broken = runtime.start(app("broken"), false).await.expect("start");
    exit(&runtime, &broken.process_id).await;
    let diagnosis = runtime.diagnose(&broken.process_id).expect("diagnose");
    assert_eq!((diagnosis.category.as_str(), diagnosis.actor.as_str()), ("service_unreachable", "agent"));
    assert_eq!(diagnosis.service.expect("service").project_app, "db");
    let errors =
        runtime.errors(&GetErrorsRequest { process_id: broken.process_id.clone(), ..GetErrorsRequest::default() }).expect("errors");
    assert_eq!(errors.total_errors, 1, "{errors:?}");
    assert!(!runtime.outcome(&broken.process_id).expect("outcome").success);
    runtime.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn logs_cursor_filters_and_compaction() {
    let project = Project::new("logs");
    let runtime = project.runtime("");
    let started =
        runtime.start(sh("for i in 1 2 3; do echo 'INFO tick'; done; echo 'ERROR boom' >&2; echo done"), false).await.expect("start");
    exit(&runtime, &started.process_id).await;
    let id = started.process_id.clone();
    let all = runtime.logs(&GetLogsRequest { process_id: id.clone(), ..GetLogsRequest::default() }).expect("logs");
    assert_eq!(all.returned_lines, 5);
    assert_eq!(all.source, "memory");
    let errors =
        runtime.logs(&GetLogsRequest { process_id: id.clone(), level: "error".into(), ..GetLogsRequest::default() }).expect("level");
    assert_eq!(errors.entries.iter().map(|e| e.line.as_str()).collect::<Vec<_>>(), ["ERROR boom"]);
    let stderr =
        runtime.logs(&GetLogsRequest { process_id: id.clone(), stream: "stderr".into(), ..GetLogsRequest::default() }).expect("stderr");
    assert_eq!(stderr.returned_lines, 1);
    let compact = runtime.logs(&GetLogsRequest { process_id: id.clone(), compact: true, ..GetLogsRequest::default() }).expect("compact");
    assert_eq!(compact.entries[0].count, 3);
    assert_eq!(compact.compacted, 2);
    let tail =
        runtime.logs(&GetLogsRequest { process_id: id.clone(), since: all.cursor.clone(), ..GetLogsRequest::default() }).expect("tail");
    assert!(tail.entries.is_empty());
    assert_eq!(tail.cursor, all.cursor);
    assert!(runtime.logs(&GetLogsRequest { process_id: id.clone(), since: "soon".into(), ..GetLogsRequest::default() }).is_err());
    assert!(runtime.logs(&GetLogsRequest { process_id: id.clone(), pattern: "(".into(), ..GetLogsRequest::default() }).is_err());
    assert_eq!(runtime.clear_logs(&id, "stdout").expect("clear").removed, 4);
    assert!(matches!(
        runtime.logs(&GetLogsRequest { process_id: "nope".into(), ..GetLogsRequest::default() }),
        Err(Error::UnknownProcess(_))
    ));
    runtime.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn sqlite_archive_backfills_evicted_lines() {
    let project = Project::new("archive");
    let runtime = project.runtime("[runtime]\nlog_store = \"sqlite\"\nlog_buffer_lines = 5\n");
    let started = runtime.start(sh("for i in $(seq 1 20); do echo line$i; done"), false).await.expect("start");
    exit(&runtime, &started.process_id).await;
    runtime.archive().expect("archive").flush();
    let logs =
        runtime.logs(&GetLogsRequest { process_id: started.process_id.clone(), lines: 12, ..GetLogsRequest::default() }).expect("logs");
    assert_eq!(logs.source, "memory+db");
    assert_eq!(logs.returned_lines, 12);
    assert_eq!(logs.entries.first().map(|e| e.line.as_str()), Some("line9"));
    assert_eq!(logs.entries.last().map(|e| e.line.as_str()), Some("line20"));
    runtime.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn wait_for_log_timeouts_failures_and_exits() {
    let project = Project::new("waits");
    let runtime = project.runtime("");
    let started = runtime.start(sh("echo starting; sleep 0.3; echo 'fatal: bad'; sleep 30"), false).await.expect("start");
    let id = started.process_id.clone();
    let failed = runtime
        .wait_for_log(&WaitForLogRequest {
            process_id: id.clone(),
            contains: "never".into(),
            fail_contains: "fatal".into(),
            timeout_ms: 10_000,
            ..WaitForLogRequest::default()
        })
        .await
        .expect("wait");
    assert!(failed.failed && !failed.matched);
    let timeout = runtime
        .wait_for_log(&WaitForLogRequest {
            process_id: id.clone(),
            contains: "never".into(),
            since: "now".into(),
            timeout_ms: 200,
            ..WaitForLogRequest::default()
        })
        .await
        .expect("timeout");
    assert!(timeout.timeout);
    assert!(
        runtime.wait_for_log(&WaitForLogRequest { process_id: id.clone(), ready: true, ..WaitForLogRequest::default() }).await.is_err()
    );
    assert!(
        runtime
            .wait_for_log(&WaitForLogRequest {
                process_id: id.clone(),
                timeout_ms: 700_000,
                contains: "x".into(),
                ..WaitForLogRequest::default()
            })
            .await
            .is_err()
    );
    runtime.signal(&SignalProcessRequest { process_id: id.clone(), signal: "SIGTERM".into() }).expect("signal");
    let gone = runtime
        .wait_for_log(&WaitForLogRequest {
            process_id: id.clone(),
            contains: "never".into(),
            since: "now".into(),
            timeout_ms: 10_000,
            ..WaitForLogRequest::default()
        })
        .await
        .expect("exit");
    assert!(gone.exited, "{gone:?}");
    let timed = runtime.start(sh("sleep 30"), false).await.expect("start");
    let still = runtime.wait_for_exit(&WaitForExitRequest { process_id: timed.process_id.clone(), timeout_ms: 100 }).await.expect("wait");
    assert!(still.timeout && !still.exited);
    runtime.remove(&timed.process_id, true).await.expect("remove");
    assert!(runtime.status(&timed.process_id).is_err());
    runtime.shutdown().await.expect("shutdown");
}

#[derive(Default)]
struct Recorder(Mutex<Vec<(String, Value, String)>>);

impl Auditor for Recorder {
    fn record(&self, tool: &str, args: Value, result: &str, _caller: &str) {
        self.0.lock().expect("lock").push((tool.into(), args, result.into()));
    }
}

#[tokio::test]
async fn restricted_policy_denies_and_audits() {
    let project = Project::new("policy");
    let runtime = project.runtime("[runtime.security]\nmode = \"restricted\"\nallowed_commands = [\"sh\"]\nallowed_workdirs = [\"${project}\"]\nallow_stdin = false\nreveal_secrets = false\n");
    let recorder = Arc::new(Recorder::default());
    runtime.set_auditor(recorder.clone());
    let denied = runtime.start(StartRequest { command: "/bin/echo".into(), ..StartRequest::default() }, false).await.expect_err("denied");
    assert!(matches!(&denied, Error::Denied(d) if d.rule == "allowed_commands"), "{denied}");
    let started = runtime.start(sh("sleep 30"), false).await.expect("allowed");
    assert!(matches!(runtime.send_stdin(&started.process_id, "x"), Err(Error::Denied(_))));
    assert!(
        runtime
            .process_env(&ProcessEnvRequest { process_id: started.process_id.clone(), reveal: true, ..ProcessEnvRequest::default() })
            .is_err()
    );
    let records = recorder.0.lock().expect("lock").clone();
    assert_eq!(
        records.iter().map(|(tool, _, result)| (tool.as_str(), result.as_str())).collect::<Vec<_>>(),
        [
            ("start_process", "policy_denied: allowed_commands"),
            ("send_stdin", "policy_denied: allow_stdin"),
            ("get_process_env", "policy_denied: reveal_secrets"),
        ]
    );
    runtime.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn start_guard_blocks_unless_forced() {
    let project = Project::new("guard");
    let runtime = project.runtime("");
    runtime.set_start_guard(Arc::new(|spec| {
        if spec.args.iter().any(|a| a.contains("dup")) { Err("failed_precondition: duplicate".into()) } else { Ok(()) }
    }));
    assert!(matches!(runtime.start(sh("echo dup"), false).await, Err(Error::Precondition(_))));
    let forced = runtime.start(sh("echo dup"), true).await.expect("forced");
    exit(&runtime, &forced.process_id).await;
    runtime.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn events_stats_apps_and_policy_changes() {
    let project = Project::new("events");
    std::fs::create_dir_all(project.dir.join("web")).expect("mkdir");
    project.write("web/package.json", "{\"scripts\":{\"dev\":\"vite\"}}");
    let runtime = project.runtime("[apps.web]\nworkdir = \"web\"\n[apps.gone]\nworkdir = \"missing\"\ncommand = [\"x\"]\n[apps.svc]\ncommand = [\"sleep\", \"1\"]\n[apps.svc.modes.fast]\ncommand = [\"true\"]\n");
    let subscription = runtime.subscribe_events("agent", &SubscribeEventsRequest::default()).expect("subscribe").subscription_id;
    let started = runtime.start(sh("exit 3"), false).await.expect("start");
    exit(&runtime, &started.process_id).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let events = runtime.get_events(&subscription, 0).expect("events");
    let kinds: Vec<&str> = events.events.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(kinds.first(), Some(&"process.started"), "{kinds:?}");
    assert!(kinds.len() >= 2, "{kinds:?}");
    let stats = runtime.stats();
    assert_eq!(stats.total_processes, 1);
    let apps = runtime.apps().apps;
    assert_eq!(apps.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["svc", "web"]);
    let web = &apps[1];
    assert_eq!((web.command.as_str(), web.args.as_slice()), ("npm", ["run".to_owned(), "dev".to_owned()].as_slice()));
    assert_eq!(apps[0].modes[0].name, "fast");
    assert!(
        runtime
            .set_restart_policy(&SetRestartPolicyRequest { process_id: started.process_id.clone(), policy: "sometimes".into() })
            .is_err()
    );
    runtime
        .set_restart_policy(&SetRestartPolicyRequest { process_id: started.process_id.clone(), policy: "always".into() })
        .expect("policy");
    assert_eq!(runtime.status(&started.process_id).expect("status").restart_policy, "always");
    runtime.unsubscribe_events("agent", &subscription).expect("unsubscribe");
    runtime.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn shells_run_on_a_terminal_in_the_process_context() {
    let project = Project::new("shell");
    let runtime = project.runtime("");
    let target = runtime.start(StartRequest { env: vec!["MARKER=from-target".into()], ..sh("sleep 30") }, false).await.expect("start");
    let shell = runtime
        .open_shell(&OpenShellRequest { process_id: target.process_id.clone(), shell: "/bin/sh".into(), ..OpenShellRequest::default() })
        .await
        .expect("shell");
    assert_eq!(shell.workdir, project.dir.display().to_string());
    runtime.send_stdin(&shell.process_id, "echo marker=$MARKER\n").expect("stdin");
    let seen = runtime
        .wait_for_log(&WaitForLogRequest {
            process_id: shell.process_id.clone(),
            contains: "marker=from-target".into(),
            timeout_ms: 10_000,
            ..WaitForLogRequest::default()
        })
        .await
        .expect("wait");
    assert!(seen.matched, "{:?}", lines(&runtime, &shell.process_id));
    assert!(runtime.open_shell(&OpenShellRequest::default()).await.is_err());
    runtime.shutdown().await.expect("shutdown");
}
