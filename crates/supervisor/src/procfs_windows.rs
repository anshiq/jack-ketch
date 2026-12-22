use std::collections::{BTreeSet, HashSet};

use sysinfo::{Pid, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System, UpdateKind};

use crate::cgroup::Usage;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listener {
    pub port: u16,
    pub pid: u32,
    pub command: String,
    pub address: String,
}

pub fn supported() -> bool {
    true
}

fn system(kind: ProcessRefreshKind) -> Option<System> {
    let mut system = System::new().ok()?;
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
    Some(system)
}

fn one(pid: u32, kind: ProcessRefreshKind) -> Option<System> {
    let mut system = System::new().ok()?;
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[Pid::from_u32(pid)]), true, kind);
    Some(system)
}

fn tree_in(system: &System, root: u32) -> Vec<u32> {
    let mut out = vec![root];
    let mut index = 0;
    while index < out.len() {
        let parent = Pid::from_u32(out[index]);
        for (pid, process) in system.processes() {
            if process.parent() == Some(parent) && !out.contains(&pid.as_u32()) {
                out.push(pid.as_u32());
            }
        }
        index += 1;
    }
    out
}

pub fn tree_pids(root: u32) -> Vec<u32> {
    if root == 0 {
        return Vec::new();
    }
    system(ProcessRefreshKind::nothing()).map_or_else(|| vec![root], |system| tree_in(&system, root))
}

pub(crate) fn tree_usage(root: u32) -> Usage {
    let Some(system) = system(ProcessRefreshKind::nothing().with_memory().with_cpu()) else { return Usage::default() };
    let mut usage = Usage::default();
    for pid in tree_in(&system, root) {
        if let Some(process) = system.process(Pid::from_u32(pid)) {
            usage.memory_bytes += process.memory();
            usage.cpu_nanos += process.accumulated_cpu_time().saturating_mul(1_000_000);
        }
    }
    usage
}

pub(crate) fn alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    one(pid, ProcessRefreshKind::nothing())
        .and_then(|system| {
            system.process(Pid::from_u32(pid)).map(|process| !matches!(process.status(), ProcessStatus::Zombie | ProcessStatus::Dead))
        })
        .unwrap_or(false)
}

pub(crate) fn kill(pid: u32) -> bool {
    one(pid, ProcessRefreshKind::nothing())
        .and_then(|system| system.process(Pid::from_u32(pid)).map(sysinfo::Process::kill))
        .unwrap_or(false)
}

pub fn listening_ports(root: u32) -> Vec<u16> {
    if root == 0 {
        return Vec::new();
    }
    let tree: HashSet<u32> = tree_pids(root).into_iter().collect();
    let ports: BTreeSet<u16> =
        listeners::get_all().unwrap_or_default().into_iter().filter(|l| tree.contains(&l.process.pid)).map(|l| l.socket.port()).collect();
    ports.into_iter().collect()
}

pub fn listeners() -> Vec<Listener> {
    let mut seen = HashSet::new();
    let mut out: Vec<Listener> = listeners::get_all()
        .unwrap_or_default()
        .into_iter()
        .filter(|l| seen.insert((l.socket.port(), l.process.pid)))
        .map(|l| Listener {
            port: l.socket.port(),
            pid: l.process.pid,
            command: command_line(l.process.pid),
            address: l.socket.ip().to_string(),
        })
        .collect();
    out.sort_by_key(|listener| (listener.port, listener.pid));
    out
}

pub fn command_line(pid: u32) -> String {
    let Some(system) = one(pid, ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always).with_exe(UpdateKind::Always)) else {
        return String::new();
    };
    let Some(process) = system.process(Pid::from_u32(pid)) else { return String::new() };
    let command = match process.cmd() {
        parts if !parts.is_empty() => parts.iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>().join(" "),
        _ => process.exe().map(|p| p.display().to_string()).unwrap_or_else(|| process.name().to_string_lossy().into_owned()),
    };
    match command.char_indices().nth(300) {
        Some((cut, _)) => format!("{}…", &command[..cut]),
        None => command,
    }
}
