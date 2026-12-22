#![cfg(windows)]

use std::time::{Duration, Instant};

use jk_logs::{Query, Stream};
use jk_supervisor::{Error, Info, Io, ManagedProcess, Manager, Options, Signal, StartSpec, Status, pid_alive, procfs};

const PATIENCE: Duration = Duration::from_secs(20);

fn manager() -> Manager {
    Manager::new(Options { default_grace: Duration::from_millis(500), ..Options::default() })
}

fn cmd(script: &str) -> StartSpec {
    StartSpec::new("cmd.exe", ["/D", "/C", script], std::env::temp_dir())
}

async fn exited(process: &ManagedProcess) -> Info {
    tokio::time::timeout(PATIENCE, process.wait_exit()).await.expect("process exits in time")
}

fn lines(process: &ManagedProcess) -> Vec<String> {
    process.logs().query(&Query::default()).entries.into_iter().map(|entry| entry.line.trim_end().to_owned()).collect()
}

async fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !check() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn captures_stdout_lines_and_exit_code() {
    let manager = manager();
    let process = manager.start(cmd("echo a& echo b")).await.expect("starts");
    let info = exited(&process).await;
    assert_eq!(info.status, Status::Exited);
    assert_eq!(info.exit_code, Some(0));
    assert_eq!(lines(&process), ["a", "b"]);
}

#[tokio::test]
async fn captures_stderr_and_failure_code() {
    let manager = manager();
    let process = manager.start(cmd("1>&2 echo boom& exit 3")).await.expect("starts");
    let info = exited(&process).await;
    assert_eq!(info.exit_code, Some(3));
    let entries = process.logs().query(&Query::default()).entries;
    assert_eq!(entries[0].stream, Stream::Stderr);
    assert_eq!(entries[0].line.trim_end(), "boom");
}

#[tokio::test]
async fn stopping_kills_the_whole_process_tree() {
    let manager = manager();
    let process = manager.start(cmd("ping -n 60 127.0.0.1 >NUL")).await.expect("starts");
    let root = process.info().pid.expect("pid");
    let mut tree = Vec::new();
    eventually("child process", || {
        tree = procfs::tree_pids(root);
        tree.len() > 1
    })
    .await;
    assert!(tree.iter().all(|pid| pid_alive(*pid)));
    let begun = Instant::now();
    manager.stop(process.id()).await.expect("stops");
    assert!(begun.elapsed() < Duration::from_secs(5));
    assert_eq!(process.info().status, Status::Stopped);
    eventually("whole tree to die", || tree.iter().all(|pid| !pid_alive(*pid))).await;
}

#[tokio::test]
async fn resource_usage_is_sampled_from_the_tree() {
    let manager = manager();
    let process = manager.start(cmd("ping -n 60 127.0.0.1 >NUL")).await.expect("starts");
    eventually("memory sample", || process.usage().is_some_and(|usage| usage.memory_bytes > 0)).await;
    manager.stop(process.id()).await.expect("stops");
}

#[tokio::test]
async fn stdin_reaches_the_process() {
    let manager = manager();
    let spec = StartSpec::new("cmd.exe", ["/D", "/V:ON", "/C", "set /p LINE=& echo got:!LINE!"], std::env::temp_dir());
    let process = manager.start(spec).await.expect("starts");
    process.send_stdin(b"hello\r\n").expect("stdin accepted");
    exited(&process).await;
    assert_eq!(lines(&process), ["got:hello"]);
}

#[tokio::test]
async fn explicit_env_replaces_inherited_env() {
    let manager = manager();
    let mut spec = cmd("echo foo=%FOO%");
    spec.env = Some(vec![("FOO".into(), "bar".into()), ("SystemRoot".into(), std::env::var("SystemRoot").unwrap_or_default())]);
    let process = manager.start(spec).await.expect("starts");
    exited(&process).await;
    assert_eq!(lines(&process), ["foo=bar"]);
}

#[tokio::test]
async fn kill_signal_ends_a_running_process_and_usr_signals_are_refused() {
    let manager = manager();
    let process = manager.start(cmd("ping -n 60 127.0.0.1 >NUL")).await.expect("starts");
    assert!(matches!(manager.signal(process.id(), Signal::Usr1), Err(Error::Signal(_))));
    manager.signal(process.id(), Signal::Kill).expect("signal delivered");
    let info = exited(&process).await;
    assert_eq!((info.exit_code, info.exit_signal.as_deref()), (Some(-1), Some("SIGKILL")));
    assert!(matches!(manager.signal(process.id(), Signal::Term), Err(Error::NotRunning(_))));
}

#[tokio::test]
#[ignore = "Wine does not forward ConPTY output; run with --include-ignored on Windows"]
async fn pty_processes_get_a_console_and_a_byte_tape() {
    let manager = manager();
    let mut spec = cmd("echo hello-console");
    spec.io = Io::Pty { rows: 24, cols: 80 };
    let process = manager.start(spec).await.expect("starts");
    assert!(process.info().terminal);
    eventually("console output", || lines(&process).iter().any(|line| line.contains("hello-console"))).await;
    exited(&process).await;
    let tape = process.terminal().expect("tape kept after exit");
    assert!(String::from_utf8_lossy(&tape.read_from(0).data).contains("hello-console"));
}
