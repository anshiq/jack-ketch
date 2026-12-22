use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process, test_kill_process};
use tokio::net::{UnixListener, UnixStream};

pub type Stream = UnixStream;
pub type Accepted = UnixStream;

pub async fn connect(path: &Path) -> io::Result<Stream> {
    UnixStream::connect(path).await
}

pub struct Listener {
    inner: UnixListener,
    uid: rustix::process::Uid,
}

impl Listener {
    pub fn bind(path: &Path) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
        let _ = std::fs::remove_file(path);
        let inner = UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        Ok(Self { inner, uid: rustix::process::getuid() })
    }

    pub async fn accept(&mut self) -> io::Result<Accepted> {
        loop {
            let (stream, _) = self.inner.accept().await?;
            let peer = rustix::net::sockopt::socket_peercred(&stream).ok();
            if peer.is_some_and(|cred| cred.uid == self.uid) {
                return Ok(stream);
            }
        }
    }
}

fn pid(raw: u32) -> Option<Pid> {
    i32::try_from(raw).ok().and_then(Pid::from_raw)
}

pub fn pid_alive(raw: u32) -> bool {
    pid(raw).is_some_and(|pid| matches!(test_kill_process(pid), Ok(()) | Err(Errno::PERM)))
}

pub fn terminate(raw: u32) -> io::Result<()> {
    let pid = pid(raw).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("invalid pid {raw}")))?;
    kill_process(pid, Signal::TERM).map_err(io::Error::from)
}

pub fn kill(raw: u32) -> io::Result<()> {
    let pid = pid(raw).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("invalid pid {raw}")))?;
    kill_process(pid, Signal::KILL).map_err(io::Error::from)
}

pub fn detach(command: &mut std::process::Command) {
    std::os::unix::process::CommandExt::process_group(command, 0);
}
