use jk_integrate::{Options, Scope, plan};

fn main() {
    let project = std::env::var("PARITY_PROJECT").unwrap_or_default();
    let mut out = Vec::new();
    for id in ["claude-code", "claude-desktop", "codex", "gemini", "cursor", "vscode-copilot", "zed"] {
        for scope in [Scope::User, Scope::Project, Scope::Local] {
            for remove in [false, true] {
                let options = Options { project_dir: project.clone(), command: "/usr/bin/jack-ketch".into() };
                let item = match plan(id, scope, &options, remove) {
                    Ok(changes) => changes
                        .iter()
                        .filter(|c| !c.path.ends_with(".md"))
                        .map(|c| serde_json::json!({"path": c.path, "changed": c.changed, "after": c.after()}))
                        .collect::<Vec<_>>()
                        .into(),
                    Err(err) => serde_json::json!({"error": err}),
                };
                out.push(serde_json::json!({"id": id, "scope": scope.as_str(), "remove": remove, "result": item}));
            }
        }
    }
    println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
}
