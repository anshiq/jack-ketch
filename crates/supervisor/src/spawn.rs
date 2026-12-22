use std::io::{Read, Write};
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use jk_logs::{ProcessLogs, Stream};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::lines::LineSplitter;
use crate::tape::OutputTape;

const READ_CHUNK: usize = 64 * 1024;

pub(crate) type StdinSender = mpsc::UnboundedSender<Vec<u8>>;
pub(crate) type SharedMaster = Arc<Mutex<Box<dyn MasterPty + Send>>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ExitOutcome {
    pub code: i32,
    pub signal: Option<String>,
}

pub(crate) struct Launch<'a> {
    pub program: &'a str,
    pub args: &'a [String],
    pub workdir: &'a Path,
    pub env: Option<&'a [(String, String)]>,
    pub logs: Arc<ProcessLogs>,
}

pub(crate) struct Spawned {
    pub pid: u32,
    pub stdin: StdinSender,
    pub exit: BoxFuture<'static, ExitOutcome>,
    pub readers: Vec<JoinHandle<()>>,
    pub master: Option<SharedMaster>,
    pub handle: Option<isize>,
}

#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(windows)]
fn raw_handle(child: &tokio::process::Child) -> Option<isize> {
    child.raw_handle().map(|handle| handle as isize)
}

#[cfg(not(windows))]
fn raw_handle(_child: &tokio::process::Child) -> Option<isize> {
    None
}

#[cfg(windows)]
fn pty_handle(child: &(dyn portable_pty::Child + Send + Sync)) -> Option<isize> {
    child.as_raw_handle().map(|handle| handle as isize)
}

#[cfg(not(windows))]
fn pty_handle(_child: &(dyn portable_pty::Child + Send + Sync)) -> Option<isize> {
    None
}

fn workdir(path: &Path) -> &Path {
    if path.as_os_str().is_empty() { Path::new(".") } else { path }
}

pub(crate) fn spawn_pipes(launch: Launch<'_>) -> Result<Spawned, String> {
    let mut command = tokio::process::Command::new(launch.program);
    command
        .args(launch.args)
        .current_dir(workdir(launch.workdir))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(false);
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    if let Some(env) = launch.env {
        command.env_clear().envs(env.iter().map(|(key, value)| (key, value)));
    }
    let mut child = command.spawn().map_err(|err| err.to_string())?;
    let pid = child.id().ok_or_else(|| "child exited before reporting a pid".to_owned())?;
    let handle = raw_handle(&child);
    let mut readers = Vec::with_capacity(2);
    if let Some(stdout) = child.stdout.take() {
        readers.push(tokio::spawn(pump(stdout, Arc::clone(&launch.logs), Stream::Stdout)));
    }
    if let Some(stderr) = child.stderr.take() {
        readers.push(tokio::spawn(pump(stderr, Arc::clone(&launch.logs), Stream::Stderr)));
    }
    let (stdin, mut queue) = mpsc::unbounded_channel::<Vec<u8>>();
    if let Some(mut pipe) = child.stdin.take() {
        tokio::spawn(async move {
            while let Some(data) = queue.recv().await {
                if pipe.write_all(&data).await.is_err() || pipe.flush().await.is_err() {
                    return;
                }
            }
        });
    }
    let exit = Box::pin(async move {
        match child.wait().await {
            Ok(status) => outcome(status),
            Err(_) => ExitOutcome { code: -1, signal: None },
        }
    });
    Ok(Spawned { pid, stdin, exit, readers, master: None, handle })
}

pub(crate) fn spawn_pty(launch: Launch<'_>, tape: Arc<OutputTape>, rows: u16, cols: u16) -> Result<Spawned, String> {
    let size = PtySize { rows: rows.max(1), cols: cols.max(1), pixel_width: 0, pixel_height: 0 };
    let pair = native_pty_system().openpty(size).map_err(|err| err.to_string())?;
    let mut builder = CommandBuilder::new(launch.program);
    builder.args(launch.args);
    builder.cwd(workdir(launch.workdir));
    if let Some(env) = launch.env {
        builder.env_clear();
        for (key, value) in env {
            builder.env(key, value);
        }
    }
    if builder.get_env("TERM").is_none() {
        builder.env("TERM", "xterm-256color");
    }
    let mut child = pair.slave.spawn_command(builder).map_err(|err| err.to_string())?;
    drop(pair.slave);
    let pid = child.process_id().ok_or_else(|| "child exited before reporting a pid".to_owned())?;
    let handle = pty_handle(child.as_ref());
    let mut reader = pair.master.try_clone_reader().map_err(|err| err.to_string())?;
    let mut writer = pair.master.take_writer().map_err(|err| err.to_string())?;
    let logs = launch.logs;
    let reader_task = tokio::task::spawn_blocking(move || {
        let mut splitter = LineSplitter::default();
        let mut buffer = vec![0u8; READ_CHUNK];
        while let Ok(read) = reader.read(&mut buffer) {
            if read == 0 {
                break;
            }
            tape.append(&buffer[..read]);
            splitter.push(&buffer[..read], |line| {
                logs.append(Stream::Stdout, line);
            });
        }
        splitter.finish(|line| {
            logs.append(Stream::Stdout, line);
        });
    });
    let (stdin, mut queue) = mpsc::unbounded_channel::<Vec<u8>>();
    tokio::task::spawn_blocking(move || {
        while let Some(data) = queue.blocking_recv() {
            if writer.write_all(&data).is_err() || writer.flush().is_err() {
                return;
            }
        }
    });
    let waiter = tokio::task::spawn_blocking(move || child.wait());
    let exit = Box::pin(async move {
        match waiter.await {
            Ok(Ok(status)) => match status.signal() {
                Some(signal) => ExitOutcome { code: -1, signal: Some(signal.to_owned()) },
                None => ExitOutcome { code: i32::try_from(status.exit_code()).unwrap_or(-1), signal: None },
            },
            _ => ExitOutcome { code: -1, signal: None },
        }
    });
    Ok(Spawned { pid, stdin, exit, readers: vec![reader_task], master: Some(Arc::new(Mutex::new(pair.master))), handle })
}

async fn pump(mut source: impl AsyncRead + Unpin, logs: Arc<ProcessLogs>, stream: Stream) {
    let mut splitter = LineSplitter::default();
    let mut buffer = vec![0u8; READ_CHUNK];
    while let Ok(read) = source.read(&mut buffer).await {
        if read == 0 {
            break;
        }
        splitter.push(&buffer[..read], |line| {
            logs.append(stream, line);
        });
    }
    splitter.finish(|line| {
        logs.append(stream, line);
    });
}

#[cfg(unix)]
fn outcome(status: std::process::ExitStatus) -> ExitOutcome {
    use std::os::unix::process::ExitStatusExt;
    match (status.code(), status.signal()) {
        (Some(code), _) => ExitOutcome { code, signal: None },
        (None, Some(signal)) => ExitOutcome { code: -1, signal: Some(crate::signal::signal_name(signal)) },
        (None, None) => ExitOutcome { code: -1, signal: None },
    }
}

#[cfg(not(unix))]
fn outcome(status: std::process::ExitStatus) -> ExitOutcome {
    ExitOutcome { code: status.code().unwrap_or(-1), signal: None }
}
