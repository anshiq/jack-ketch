use std::process::ExitCode;
use std::sync::Arc;

use jk_credentials::KeySource;
use jk_engine::{Engine, EngineOptions};
use jk_secrets::Key;
use jk_store::Store;

#[tokio::main(flavor = "multi_thread")]
async fn main() -> ExitCode {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("usage: cargo run -p jk-engine --example startup -- <copy of state.db>");
        return ExitCode::FAILURE;
    };
    let store = match Store::open(&path) {
        Ok(store) => Arc::new(store),
        Err(err) => {
            eprintln!("startup: {err}");
            return ExitCode::FAILURE;
        }
    };
    let keys: Arc<dyn KeySource> = Arc::new(Key::from_bytes([0; 32]));
    let data_dir = std::path::Path::new(&path).parent().map(std::path::Path::to_path_buf).unwrap_or_default();
    let engine = Engine::new(store, EngineOptions { data_dir, version: "inspect".into(), keys: Some(keys) });
    let (converted, failures) = engine.convert_stored_configs();
    println!("configs converted from YAML: {converted}, failures: {}", failures.len());
    for failure in failures {
        println!("  {failure}");
    }
    println!("stale sessions closed: {}", engine.close_stale_sessions());
    println!("stale instances closed: {}", engine.close_stale_instances());
    match engine.nested_projects() {
        Ok(nested) => {
            println!("nested projects: {}", nested.len());
            for project in nested {
                println!("  {} inside {} ({} apps)", project.child.project_name, project.parent.project_name, project.apps.len());
            }
        }
        Err(err) => println!("nested projects failed: {err}"),
    }
    println!("ports view entries: {}", engine.ports().ports.len());
    engine.close().await;
    ExitCode::SUCCESS
}
