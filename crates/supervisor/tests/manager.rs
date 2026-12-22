#![cfg(unix)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use jk_events::EventKind;
use jk_logs::{Query, Stream};
use jk_supervisor::{
    AdoptRecord, Error, HealthSpec, HealthState, Info, Io, ManagedProcess, Manager, Options, ResourceLimits, RestartPolicy, RestartSpec,
    Signal, StartSpec, Status, Supervision, pid_alive,
};

const PATIENCE: Duration = Duration::from_secs(15);

fn manager() -> Manager {
    Manager::new(Options { default_grace: Duration::from_millis(500), ..Options::default() })
}

fn sh(script: &str) -> StartSpec {
    StartSpec::new("/bin/sh", ["-c", script], std::env::temp_dir())
}

async fn exited(process: &ManagedProcess) -> Info {
    tokio::time::timeout(PATIENCE, process.wait_exit()).await.expect("process exits in time")
}

fn lines(process: &ManagedProcess) -> Vec<String> {
    process.logs().query(&Query::default()).entries.into_iter().map(|entry| entry.line).collect()
}

async fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !check() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn line_seen(process: &ManagedProcess, needle: &str) {
    eventually(needle, || lines(process).iter().any(|line| line.contains(needle))).await;
}

#[tokio::test]
async fn start_returns_immediately_with_a_running_pid() {
    let manager = manager();
    let begun = Instant::now();
    let process = manager.start(sh("sleep 5")).await.expect("starts");
    assert!(begun.elapsed() < Duration::from_secs(1));
    let info = process.info();
    assert_eq!(info.status, Status::Running);
    assert!(info.pid.is_some_and(pid_alive));
    assert!(info.instance_id.is_some_and(|id| id.starts_with("run_")));
    manager.stop(process.id()).await.expect("stops");
}

#[tokio::test]
async fn captures_stdout_lines_and_exit_code() {
    let manager = manager();
    let process = manager.start(sh("printf 'a\\nb\\n'")).await.expect("starts");
    let info = exited(&process).await;
    assert_eq!(info.status, Status::Exited);
    assert_eq!(info.exit_code, Some(0));
    assert_eq!(lines(&process), ["a", "b"]);
}

#[tokio::test]
async fn captures_stderr_and_failure_code() {
    let manager = manager();
    let process = manager.start(sh("echo boom >&2; exit 3")).await.expect("starts");
    let info = exited(&process).await;
    assert_eq!(info.exit_code, Some(3));
    let entries = process.logs().query(&Query::default()).entries;
    assert_eq!(entries[0].stream, Stream::Stderr);
    assert_eq!(entries[0].line, "boom");
}

#[tokio::test]
async fn invalid_specs_are_rejected_without_registering() {
    let manager = manager();
    let missing = manager.start(StartSpec::new("/definitely/not/here", Vec::<String>::new(), ".")).await;
    assert!(matches!(missing, Err(Error::Spawn { .. })));
    assert!(matches!(manager.start(StartSpec::new("", Vec::<String>::new(), ".")).await, Err(Error::EmptyCommand)));
    assert!(matches!(manager.start(sh("true").clone_with_workdir("/no/such/dir")).await, Err(Error::Workdir { .. })));
    assert!(manager.list().is_empty());
}

trait WithWorkdir {
    fn clone_with_workdir(self, dir: &str) -> Self;
}

impl WithWorkdir for StartSpec {
    fn clone_with_workdir(mut self, dir: &str) -> Self {
        self.workdir = dir.into();
        self
    }
}

#[tokio::test]
async fn stop_is_graceful_when_the_process_honours_sigterm() {
    let manager = manager();
    let process = manager.start(sh("trap 'echo bye; exit 0' TERM; echo ready; while :; do sleep 0.05; done")).await.expect("starts");
    line_seen(&process, "ready").await;
    manager.stop(process.id()).await.expect("stops");
    let info = process.info();
    assert_eq!(info.status, Status::Stopped);
    assert_eq!(info.exit_code, Some(0));
    assert!(lines(&process).contains(&"bye".to_owned()));
}

#[tokio::test]
async fn stop_escalates_to_sigkill_after_grace() {
    let manager = manager();
    let mut spec = sh("trap '' TERM; echo ready; while :; do sleep 0.05; done");
    spec.grace = Some(Duration::from_millis(200));
    let process = manager.start(spec).await.expect("starts");
    line_seen(&process, "ready").await;
    let begun = Instant::now();
    manager.stop(process.id()).await.expect("stops");
    assert!(begun.elapsed() < Duration::from_secs(4));
    let info = process.info();
    assert_eq!(info.status, Status::Stopped);
    assert_eq!(info.exit_signal.as_deref(), Some("SIGKILL"));
}

#[tokio::test]
async fn stopping_kills_the_whole_process_group() {
    let manager = manager();
    let process = manager.start(sh("sleep 60 & echo child=$!; wait")).await.expect("starts");
    line_seen(&process, "child=").await;
    let child: u32 = lines(&process).iter().find_map(|line| line.strip_prefix("child=")?.parse().ok()).expect("child pid");
    assert!(pid_alive(child));
    manager.stop(process.id()).await.expect("stops");
    eventually("grandchild to die", || !pid_alive(child)).await;
}

#[tokio::test]
async fn restart_keeps_identity_and_history() {
    let manager = manager();
    let process = manager.start(sh("echo run; sleep 30")).await.expect("starts");
    line_seen(&process, "run").await;
    let first = process.instance_id();
    manager.restart(process.id()).await.expect("restarts");
    eventually("second run line", || lines(&process).iter().filter(|line| *line == "run").count() == 2).await;
    let info = process.info();
    assert_ne!(info.instance_id, first);
    assert_eq!(info.restarts, 1);
    assert_eq!(info.status, Status::Running);
    assert!(manager.get(process.id()).is_some());
    manager.stop(process.id()).await.expect("stops");
}

#[tokio::test]
async fn restart_with_new_spec_replaces_the_command() {
    let manager = manager();
    let process = manager.start(sh("echo old")).await.expect("starts");
    exited(&process).await;
    manager.restart_with(process.id(), Some(sh("echo new"))).await.expect("restarts");
    line_seen(&process, "new").await;
    assert_eq!(process.spec().args[1], "echo new");
}

#[tokio::test]
async fn stdin_reaches_the_process() {
    let manager = manager();
    let process = manager.start(sh("read line; echo got:$line")).await.expect("starts");
    process.send_stdin(b"hello\n").expect("stdin accepted");
    exited(&process).await;
    assert_eq!(lines(&process), ["got:hello"]);
}

#[tokio::test]
async fn stdin_to_an_exited_process_is_refused() {
    let manager = manager();
    let process = manager.start(sh("true")).await.expect("starts");
    exited(&process).await;
    assert_eq!(process.send_stdin(b"x"), Err(Error::NotRunning(process.id().to_owned())));
}

#[tokio::test]
async fn closing_stdin_delivers_eof() {
    let manager = manager();
    let process = manager.start(sh("cat; echo eof")).await.expect("starts");
    process.send_stdin(b"piped\n").expect("stdin accepted");
    process.close_stdin();
    exited(&process).await;
    assert_eq!(lines(&process), ["piped", "eof"]);
}

#[tokio::test]
async fn lifecycle_events_are_published_in_order() {
    let manager = manager();
    let mut events = manager.events().subscribe();
    let process = manager.start(sh("exit 0")).await.expect("starts");
    exited(&process).await;
    let started = events.recv().await.expect("started");
    let ended = events.recv().await.expect("exited");
    assert_eq!((started.kind, ended.kind), (EventKind::Started, EventKind::Exited));
    assert_eq!(ended.payload["exit_code"], 0);
    assert!(ended.id > started.id);
}

#[tokio::test]
async fn shutdown_stops_every_process() {
    let manager = manager();
    let mut processes = Vec::new();
    for _ in 0..3 {
        processes.push(manager.start(sh("sleep 60")).await.expect("starts"));
    }
    manager.shutdown(Duration::from_secs(10)).await.expect("shuts down");
    assert!(processes.iter().all(|process| process.info().status == Status::Stopped));
}

#[tokio::test]
async fn shutdown_timeout_kills_stubborn_processes() {
    let manager = Manager::new(Options { default_grace: Duration::from_secs(30), ..Options::default() });
    let process = manager.start(sh("trap '' TERM; echo armed; while :; do sleep 0.05; done")).await.expect("starts");
    line_seen(&process, "armed").await;
    let pid = process.info().pid.expect("pid");
    assert_eq!(manager.shutdown(Duration::from_millis(300)).await, Err(Error::Timeout(Duration::from_millis(300))));
    eventually("the process group is killed", || !pid_alive(pid)).await;
}

#[tokio::test]
async fn terminal_processes_get_a_hangup_on_stop() {
    let manager = manager();
    let spec = StartSpec {
        io: Io::Pty { rows: 24, cols: 80 },
        ..sh("trap '' TERM; trap 'echo hup; exit 7' HUP; echo armed; while :; do sleep 0.05; done")
    };
    let process = manager.start(spec).await.expect("starts");
    line_seen(&process, "armed").await;
    let begun = Instant::now();
    manager.stop(process.id()).await.expect("stops");
    assert!(begun.elapsed() < Duration::from_millis(450), "{:?}", begun.elapsed());
}

#[tokio::test]
async fn partial_line_fragments_are_joined() {
    let manager = manager();
    let process = manager.start(sh("printf abc; sleep 0.1; printf 'def\\n'; printf tail")).await.expect("starts");
    exited(&process).await;
    assert_eq!(lines(&process), ["abcdef", "tail"]);
}

#[tokio::test]
async fn final_lines_are_flushed_before_exit_is_reported() {
    let manager = manager();
    let process = manager.start(sh("i=0; while [ $i -lt 2000 ]; do echo line$i; i=$((i+1)); done")).await.expect("starts");
    exited(&process).await;
    let all = lines(&process);
    assert_eq!(all.len(), 2000);
    assert_eq!(all.last().map(String::as_str), Some("line1999"));
}

#[tokio::test]
async fn remove_rules() {
    let manager = manager();
    let done = manager.start(sh("true")).await.expect("starts");
    exited(&done).await;
    manager.remove(done.id(), false).await.expect("removes exited");
    assert!(manager.get(done.id()).is_none());
    assert!(manager.logs().get(done.id()).is_none());

    let running = manager.start(sh("sleep 60")).await.expect("starts");
    assert!(matches!(manager.remove(running.id(), false).await, Err(Error::Busy { .. })));
    manager.remove(running.id(), true).await.expect("force removes");
    assert!(manager.get(running.id()).is_none());
    assert_eq!(running.info().status, Status::Stopped);
    assert!(matches!(manager.remove("proc_missing", true).await, Err(Error::NotFound(_))));
}

#[tokio::test]
async fn exited_processes_are_evicted_beyond_the_cap() {
    let manager = Manager::new(Options { max_exited: Some(2), ..Options::default() });
    for _ in 0..4 {
        let process = manager.start(sh("true")).await.expect("starts");
        exited(&process).await;
    }
    eventually("eviction down to the cap", || manager.list().len() <= 2).await;
}

#[tokio::test]
async fn exited_processes_expire_after_ttl() {
    let manager = Manager::new(Options { exited_ttl: Duration::from_millis(150), ..Options::default() });
    let process = manager.start(sh("true")).await.expect("starts");
    exited(&process).await;
    eventually("ttl expiry", || manager.get(process.id()).is_none()).await;
}

#[tokio::test]
async fn signals_reach_running_processes_only() {
    let manager = manager();
    assert!(matches!(manager.signal("proc_nope", Signal::Term), Err(Error::NotFound(_))));
    let process = manager.start(sh("sleep 60")).await.expect("starts");
    manager.signal(process.id(), Signal::Kill).expect("signal delivered");
    let info = exited(&process).await;
    assert_eq!(info.exit_signal.as_deref(), Some("SIGKILL"));
    assert!(matches!(manager.signal(process.id(), Signal::Term), Err(Error::NotRunning(_))));
}

#[tokio::test]
async fn on_failure_restarts_until_budget_then_crashes() {
    let manager = manager();
    let mut events = manager.events().subscribe();
    let mut spec = sh("echo attempt; exit 1");
    spec.supervision.restart =
        RestartSpec { policy: RestartPolicy::OnFailure, backoff: vec![Duration::from_millis(20)], max_restarts: Some(2) };
    let process = manager.start(spec).await.expect("starts");
    eventually("crash after budget", || process.info().status == Status::Crashed).await;
    assert_eq!(process.info().restarts, 2);
    assert_eq!(lines(&process).iter().filter(|line| *line == "attempt").count(), 3);
    assert_eq!(process.health().state, HealthState::Unhealthy);
    let mut kinds = Vec::new();
    while let Ok(event) = events.try_recv() {
        kinds.push(event.kind);
    }
    assert_eq!(kinds.iter().filter(|kind| **kind == EventKind::Restarted).count(), 2);
    assert_eq!(kinds.last(), Some(&EventKind::Crashed));
}

#[tokio::test]
async fn zero_exit_does_not_restart_under_on_failure() {
    let manager = manager();
    let mut spec = sh("true");
    spec.supervision.restart.policy = RestartPolicy::OnFailure;
    let process = manager.start(spec).await.expect("starts");
    exited(&process).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(process.info().restarts, 0);
    assert_eq!(process.info().status, Status::Exited);
}

#[tokio::test]
async fn manual_stop_never_triggers_restart() {
    let manager = manager();
    let mut spec = sh("sleep 60");
    spec.supervision.restart.policy = RestartPolicy::Always;
    let process = manager.start(spec).await.expect("starts");
    manager.stop(process.id()).await.expect("stops");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(process.info().status, Status::Stopped);
    assert_eq!(process.info().restarts, 0);
}

#[tokio::test]
async fn restart_policy_can_change_at_runtime() {
    let manager = manager();
    let process = manager.start(sh("sleep 60")).await.expect("starts");
    assert_eq!(process.restart_policy(), RestartPolicy::Never);
    manager.set_restart_policy(process.id(), RestartPolicy::Always).expect("policy set");
    assert_eq!(process.restart_policy(), RestartPolicy::Always);
    assert!(matches!("sometimes".parse::<RestartPolicy>(), Err(Error::InvalidPolicy(_))));
    manager.stop(process.id()).await.expect("stops");
}

#[tokio::test]
async fn readiness_pattern_marks_process_ready() {
    let manager = manager();
    let mut spec = sh("echo booting; sleep 0.2; echo 'listening on :3000'; sleep 60");
    spec.supervision.readiness = vec!["listening on".into()];
    let process = manager.start(spec).await.expect("starts");
    assert!(!process.is_ready());
    eventually("readiness", || process.is_ready()).await;
    manager.stop(process.id()).await.expect("stops");
}

fn health(tcp: String) -> Supervision {
    Supervision {
        health: HealthSpec {
            tcp: Some(tcp),
            interval: Some(Duration::from_millis(50)),
            timeout: Some(Duration::from_millis(200)),
            failure_threshold: Some(2),
            http: None,
        },
        ..Supervision::default()
    }
}

#[tokio::test]
async fn healthy_probe_is_reported() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("addr").to_string();
    let manager = manager();
    let mut spec = sh("sleep 60");
    spec.supervision = health(address);
    let process = manager.start(spec).await.expect("starts");
    eventually("healthy", || process.health().state == HealthState::Healthy).await;
    assert!(process.health().last_latency.is_some());
    manager.stop(process.id()).await.expect("stops");
}

#[tokio::test]
async fn unhealthy_probe_triggers_restart() {
    let manager = manager();
    let mut events = manager.events().subscribe();
    let mut spec = sh("sleep 60");
    spec.supervision = health("127.0.0.1:1".into());
    spec.supervision.restart.policy = RestartPolicy::Always;
    let process = manager.start(spec).await.expect("starts");
    eventually("restart after unhealthy", || process.info().restarts >= 1).await;
    let mut kinds = Vec::new();
    while let Ok(event) = events.try_recv() {
        kinds.push(event.kind);
    }
    assert!(kinds.contains(&EventKind::Unhealthy));
    assert!(kinds.contains(&EventKind::Restarted));
    manager.set_restart_policy(process.id(), RestartPolicy::Never).expect("policy");
    manager.stop(process.id()).await.expect("stops");
}

#[tokio::test]
async fn explicit_env_replaces_inherited_env() {
    let manager = manager();
    let mut spec = sh("echo foo=$FOO; echo home=${HOME:-unset}");
    spec.env = Some(vec![("FOO".into(), "bar".into())]);
    let process = manager.start(spec).await.expect("starts");
    exited(&process).await;
    assert_eq!(lines(&process), ["foo=bar", "home=unset"]);
}

#[tokio::test]
async fn pty_processes_get_a_terminal_and_a_byte_tape() {
    let manager = manager();
    let mut spec = sh("test -t 0 && echo interactive; read reply; printf '\\033[32mgot:%s\\033[0m\\n' \"$reply\"");
    spec.io = Io::Pty { rows: 24, cols: 80 };
    let process = manager.start(spec).await.expect("starts");
    assert!(process.info().terminal);
    line_seen(&process, "interactive").await;
    process.resize(40, 120).expect("resizes");
    process.send_stdin(b"typed\r").expect("stdin accepted");
    exited(&process).await;
    assert!(lines(&process).iter().any(|line| line.contains("got:typed")));
    let tape = process.terminal().expect("tape kept after exit");
    let raw = String::from_utf8_lossy(&tape.read_from(0).data).into_owned();
    assert!(raw.contains("\u{1b}[32mgot:typed"));
    assert!(raw.contains("typed\r\n"));
}

#[tokio::test]
async fn piped_processes_have_no_terminal() {
    let manager = manager();
    let process = manager.start(sh("sleep 60")).await.expect("starts");
    assert!(process.terminal().is_none());
    assert!(matches!(process.resize(10, 10), Err(Error::NoTerminal(_))));
    manager.stop(process.id()).await.expect("stops");
}

#[tokio::test]
async fn orphans_are_adopted_and_tracked_until_exit() {
    use std::os::unix::process::CommandExt;
    let mut orphan = std::process::Command::new("/bin/sh").args(["-c", "sleep 60"]).process_group(0).spawn().expect("orphan spawns");
    let pid = orphan.id();
    let manager = manager();
    let record = AdoptRecord {
        process_id: "proc_adopted".into(),
        instance_id: "run_adopted".into(),
        command: "/bin/sh".into(),
        workdir: std::env::temp_dir(),
        profile: "generic".into(),
        started_at: jiff::Timestamp::now(),
        pid,
    };
    let dead = AdoptRecord { process_id: "proc_dead".into(), pid: 0, ..record.clone() };
    assert_eq!(manager.adopt(vec![record.clone(), dead, record]), (1, 2));
    let process: Arc<ManagedProcess> = manager.get("proc_adopted").expect("adopted");
    assert_eq!(process.info().status, Status::Running);
    manager.signal("proc_adopted", Signal::Kill).expect("group signal");
    let _ = orphan.wait();
    let info = exited(&process).await;
    assert_eq!(info.status, Status::Exited);
}

#[tokio::test]
async fn unavailable_resource_limits_degrade_gracefully() {
    let manager = manager();
    let mut spec = sh("echo limited");
    spec.limits = ResourceLimits { memory_bytes: Some(64 << 20), cpu_quota: Some(0.5) };
    let process = manager.start(spec).await.expect("starts even without cgroup access");
    let info = exited(&process).await;
    assert_eq!(info.exit_code, Some(0));
    assert_eq!(lines(&process), ["limited"]);
}

#[tokio::test]
async fn concurrent_stdin_and_exit_do_not_race() {
    let manager = manager();
    for _ in 0..20 {
        let process = manager.start(sh("head -c 1 >/dev/null")).await.expect("starts");
        let writer = Arc::clone(&process);
        let spam = tokio::spawn(async move {
            for _ in 0..200 {
                let _ = writer.send_stdin(b"x");
                tokio::task::yield_now().await;
            }
        });
        exited(&process).await;
        spam.await.expect("writer finishes");
    }
}

#[tokio::test]
async fn crash_loop_with_concurrent_stop_and_remove() {
    let manager = manager();
    let mut spec = sh("exit 1");
    spec.supervision.restart = RestartSpec { policy: RestartPolicy::Always, backoff: vec![Duration::from_millis(5)], max_restarts: None };
    let process = manager.start(spec).await.expect("starts");
    tokio::time::sleep(Duration::from_millis(100)).await;
    let id = process.id().to_owned();
    let (stopped, removed) = tokio::join!(manager.stop(&id), manager.remove(&id, true));
    assert!(stopped.is_ok() || matches!(stopped, Err(Error::NotFound(_))));
    removed.expect("removed");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(manager.get(&id).is_none());
}
