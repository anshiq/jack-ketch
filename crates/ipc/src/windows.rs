use std::ffi::OsString;
use std::io;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::time::Duration;

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions};

pub type Stream = NamedPipeClient;
pub type Accepted = NamedPipeServer;

const PIPE_BUSY: i32 = 231;
const BUSY_RETRIES: u32 = 100;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
const DETACHED_PROCESS: u32 = 0x0000_0008;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub async fn connect(path: &Path) -> io::Result<Stream> {
    let mut attempts = 0;
    loop {
        match ClientOptions::new().open(path) {
            Err(err) if err.raw_os_error() == Some(PIPE_BUSY) && attempts < BUSY_RETRIES => {
                attempts += 1;
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            other => return other,
        }
    }
}

pub struct Listener {
    name: OsString,
    next: NamedPipeServer,
}

fn instance(name: &OsString, first: bool) -> io::Result<NamedPipeServer> {
    ServerOptions::new().first_pipe_instance(first).reject_remote_clients(true).create(name)
}

impl Listener {
    pub fn bind(path: &Path) -> io::Result<Self> {
        let name = path.as_os_str().to_owned();
        let next = instance(&name, true)?;
        Ok(Self { name, next })
    }

    pub async fn accept(&mut self) -> io::Result<Accepted> {
        loop {
            let connected = self.next.connect().await;
            let fresh = instance(&self.name, false)?;
            let pending = std::mem::replace(&mut self.next, fresh);
            if connected.is_ok() {
                return Ok(pending);
            }
        }
    }
}

fn lookup(raw: u32) -> Option<System> {
    let mut system = System::new().ok()?;
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[Pid::from_u32(raw)]), true, ProcessRefreshKind::nothing());
    Some(system)
}

pub fn pid_alive(raw: u32) -> bool {
    raw != 0 && lookup(raw).is_some_and(|system| system.process(Pid::from_u32(raw)).is_some())
}

pub fn terminate(raw: u32) -> io::Result<()> {
    let killed = lookup(raw).and_then(|system| system.process(Pid::from_u32(raw)).map(sysinfo::Process::kill)).unwrap_or(false);
    if killed { Ok(()) } else { Err(io::Error::new(io::ErrorKind::NotFound, format!("process {raw} not found"))) }
}

pub fn kill(raw: u32) -> io::Result<()> {
    terminate(raw)
}

pub fn detach(command: &mut std::process::Command) {
    command.creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS | CREATE_NO_WINDOW);
}
