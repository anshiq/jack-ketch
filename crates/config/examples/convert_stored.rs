use std::process::ExitCode;

use jk_config::{Format, normalize, parse};
use jk_store::Store;

fn main() -> ExitCode {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("usage: cargo run -p jk-config --example convert_stored -- <copy of state.db>");
        return ExitCode::FAILURE;
    };
    let store = match Store::open(&path) {
        Ok(store) => store,
        Err(err) => {
            eprintln!("convert_stored: {err}");
            return ExitCode::FAILURE;
        }
    };
    let mut checked = 0;
    let mut converted = 0;
    let mut failures = 0;
    let projects = store.projects().unwrap_or_default();
    for project in &projects {
        let mut layers = vec![("project".to_owned(), String::new())];
        layers.extend(store.workspaces(&project.id).unwrap_or_default().into_iter().map(|ws| ("workspace".to_owned(), ws.id)));
        for (layer, workspace) in layers {
            let Ok(Some(stored)) = store.config(&project.id, &layer, &workspace) else { continue };
            checked += 1;
            match normalize(&stored.content) {
                Ok(normalized) => {
                    if normalized.converted_from == Some(Format::Yaml) {
                        converted += 1;
                    }
                    match parse(&normalized.toml) {
                        Ok(reparsed) if reparsed == normalized.config => {}
                        Ok(_) => {
                            failures += 1;
                            println!("{} {layer}: round trip changed the config", project.name);
                        }
                        Err(errors) => {
                            failures += 1;
                            println!("{} {layer}: converted TOML invalid: {}", project.name, errors[0]);
                        }
                    }
                }
                Err(errors) => {
                    failures += 1;
                    println!("{} {layer}: {}", project.name, errors.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "));
                }
            }
        }
    }
    println!("stored configs: {checked}, converted from YAML: {converted}, failures: {failures}");
    if failures == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
