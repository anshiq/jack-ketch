use std::collections::{BTreeMap, HashMap, HashSet};

use jk_proto::engine::{DeclaredPort, ManagedRef, PortEntry, PortsView};
use jk_store::NewEvent;
use jk_supervisor::{Status, procfs};
use serde_json::json;

use crate::engine::{Engine, EngineError, Result};

pub const MANAGED_PORT: &str = "this port belongs to a managed process; stop it instead";

fn conflict_for(entry: &PortEntry) -> String {
    if entry.declared.is_empty() || !entry.listen || entry.own {
        return String::new();
    }
    if entry.declared.iter().any(|d| entry.managed.as_ref().is_some_and(|m| m.workspace_id == d.workspace_id && m.app == d.app)) {
        return String::new();
    }
    let declared = &entry.declared[0];
    match &entry.managed {
        Some(managed) => {
            format!("declared by {}/{} but held by another managed process ({})", declared.app, declared.name, managed.process_id)
        }
        None => format!("declared by {}/{} but held by a process jack-ketch does not manage", declared.app, declared.name),
    }
}

impl Engine {
    pub fn declared_ports(&self) -> Vec<DeclaredPort> {
        let mut out = Vec::new();
        for workspace in self.loaded_workspaces() {
            let Some(resolved) = workspace.resolved() else { continue };
            for (app, config) in &resolved.apps {
                for (name, decl) in config.ports.iter().flatten() {
                    let default = decl.default.unwrap_or(0);
                    let port = self.inner().assigned_port(workspace.workspace_id(), name).unwrap_or(default);
                    if port > 0 {
                        out.push(DeclaredPort {
                            workspace_id: workspace.workspace_id().to_owned(),
                            workspace_path: workspace.path().display().to_string(),
                            app: app.clone(),
                            name: name.clone(),
                            port,
                            default,
                        });
                    }
                }
            }
        }
        out
    }

    fn managed_by_pid(&self) -> HashMap<u32, ManagedRef> {
        let mut out = HashMap::new();
        for workspace in self.loaded_workspaces() {
            let Some(runtime) = workspace.loaded_runtime() else { continue };
            for process in runtime.manager().list() {
                let info = process.info();
                let Some(pid) = info.pid.filter(|_| matches!(info.status, Status::Running | Status::Starting | Status::Stopping)) else {
                    continue;
                };
                let spec = process.spec();
                let reference = ManagedRef {
                    process_id: info.id.clone(),
                    app: spec.app.clone().unwrap_or_default(),
                    mode: spec.mode.clone().unwrap_or_default(),
                    status: info.status.as_str().to_owned(),
                    workspace_id: workspace.workspace_id().to_owned(),
                    workspace_path: workspace.path().display().to_string(),
                };
                for child in procfs::tree_pids(pid) {
                    out.insert(child, reference.clone());
                }
            }
        }
        out
    }

    pub fn ports(&self) -> PortsView {
        let managed = self.managed_by_pid();
        let mut declared: BTreeMap<u16, Vec<DeclaredPort>> = BTreeMap::new();
        for port in self.declared_ports() {
            declared.entry(port.port).or_default().push(port);
        }
        let own = std::process::id();
        let mut listening = HashSet::new();
        let mut ports = Vec::new();
        for listener in procfs::listeners() {
            listening.insert(listener.port);
            let mut entry = PortEntry {
                port: listener.port,
                address: listener.address,
                pid: listener.pid,
                command: listener.command,
                listen: true,
                managed: managed.get(&listener.pid).cloned(),
                declared: declared.get(&listener.port).cloned().unwrap_or_default(),
                own: listener.pid == own,
                ..PortEntry::default()
            };
            entry.conflict = conflict_for(&entry);
            ports.push(entry);
        }
        for (port, list) in declared {
            if !listening.contains(&port) {
                ports.push(PortEntry { port, declared: list, ..PortEntry::default() });
            }
        }
        ports.sort_by_key(|entry| (entry.port, entry.pid));
        PortsView { supported: procfs::supported(), ports }
    }

    pub fn kill_port_holder(&self, port: u16, pid: u32, force: bool) -> Result<()> {
        if pid == 0 || pid == std::process::id() {
            return Err("refusing to signal this process".into());
        }
        if !procfs::listeners().iter().any(|l| l.port == port && l.pid == pid) {
            return Err(format!("pid {pid} does not listen on port {port} (anymore)").into());
        }
        if self.managed_by_pid().contains_key(&pid) {
            return Err(MANAGED_PORT.into());
        }
        let signalled = if force { jk_ipc::kill(pid) } else { jk_ipc::terminate(pid) };
        signalled.map_err(|err| EngineError(format!("signal pid {pid}: {err}")))?;
        let payload = json!({"port": port, "pid": pid, "force": force}).to_string();
        let _ = self.store().append_event(&NewEvent {
            ts: jiff::Timestamp::now().as_nanosecond().try_into().unwrap_or(i64::MAX),
            kind: "port.holder_signalled",
            project_id: None,
            workspace_id: None,
            process_id: None,
            instance_id: None,
            session_id: None,
            payload: Some(&payload),
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn declared(app: &str, ws: &str) -> DeclaredPort {
        DeclaredPort { workspace_id: ws.into(), app: app.into(), name: "http".into(), port: 3000, ..DeclaredPort::default() }
    }

    #[test]
    fn conflicts_follow_go_rules() {
        let mut entry = PortEntry { port: 3000, listen: true, declared: vec![declared("web", "w1")], ..PortEntry::default() };
        assert_eq!(conflict_for(&entry), "declared by web/http but held by a process jack-ketch does not manage");
        entry.managed = Some(ManagedRef { process_id: "p1".into(), app: "api".into(), workspace_id: "w1".into(), ..ManagedRef::default() });
        assert_eq!(conflict_for(&entry), "declared by web/http but held by another managed process (p1)");
        entry.managed = Some(ManagedRef { process_id: "p2".into(), app: "web".into(), workspace_id: "w1".into(), ..ManagedRef::default() });
        assert!(conflict_for(&entry).is_empty());
        entry.listen = false;
        assert!(conflict_for(&entry).is_empty());
    }
}
