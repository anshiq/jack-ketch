use std::process::ExitCode;

use jk_store::{EventQuery, Store};

fn main() -> ExitCode {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("usage: cargo run -p jk-store --example inspect -- <path/to/state.db copy>");
        return ExitCode::FAILURE;
    };
    let store = match Store::open(&path) {
        Ok(store) => store,
        Err(err) => {
            eprintln!("inspect: {err}");
            return ExitCode::FAILURE;
        }
    };
    let report = || -> jk_store::Result<()> {
        println!("schema version: {}", store.schema_version()?);
        let projects = store.projects()?;
        println!("projects: {}", projects.len());
        let mut workspaces = 0;
        let mut credentials = 0;
        let mut configs = 0;
        for project in &projects {
            let project_workspaces = store.workspaces(&project.id)?;
            workspaces += project_workspaces.len();
            credentials += store.credentials(&project.id)?.len();
            configs += usize::from(store.config(&project.id, "project", "")?.is_some());
            for workspace in &project_workspaces {
                configs += usize::from(store.config(&project.id, "workspace", &workspace.id)?.is_some());
            }
        }
        println!("workspaces: {workspaces}");
        println!("stored configs: {configs}");
        println!("credential profiles: {credentials}");
        println!("open sessions: {}", store.open_sessions(None)?.len());
        println!("live instances: {}", store.live_instances()?.len());
        println!("latest event id: {}", store.latest_event_id()?);
        println!(
            "recent events read: {}",
            store.query_events(&EventQuery { descending: true, limit: 2000, ..EventQuery::default() })?.len()
        );
        println!("latest audit id: {}", store.latest_audit_id()?);
        println!("audit rows read: {}", store.audit(None, 500)?.len());
        Ok(())
    };
    match report() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("inspect: {err}");
            ExitCode::FAILURE
        }
    }
}
