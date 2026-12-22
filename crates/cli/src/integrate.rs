use std::io::{BufRead, IsTerminal, Write};
use std::path::Path;

use clap::{Args, Subcommand};
use jk_integrate::{Change, Options, Scope, canonical_id, harnesses, lookup};

#[derive(Args)]
pub struct IntegrateArgs {
    #[command(subcommand)]
    command: Option<IntegrateCommand>,
}

#[derive(Args, Default, Clone)]
pub struct Target {
    #[arg(help = "agent ids (claude-code, claude-desktop, codex, gemini, cursor, vscode-copilot, zed, generic)")]
    agents: Vec<String>,
    #[arg(long, default_value = "", help = "user, project or local (default: user)")]
    scope: String,
    #[arg(long, default_value = "", help = "project directory for project/local scopes")]
    project: String,
    #[arg(long, help = "every detected harness")]
    detected: bool,
}

#[derive(Subcommand)]
enum IntegrateCommand {
    #[command(about = "Table of harnesses, detection and connection status")]
    List {
        #[arg(long, help = "include harnesses that need manual setup")]
        all: bool,
        #[arg(long, help = "print the full report as JSON")]
        json: bool,
        #[arg(long, default_value = "", help = "project directory for project/local scopes")]
        project: String,
    },
    #[command(about = "Install the jack-ketch MCP entry")]
    Install {
        #[command(flatten)]
        target: Target,
        #[arg(long = "dry-run", help = "print the diff without writing")]
        dry_run: bool,
        #[arg(long, short, help = "skip confirmation prompts")]
        yes: bool,
        #[arg(long, default_value = "", help = "command to write into the config (default: this binary)")]
        command: String,
        #[arg(long, help = "print per-agent results as JSON")]
        json: bool,
    },
    #[command(about = "Remove the jack-ketch MCP entry")]
    Remove {
        #[command(flatten)]
        target: Target,
        #[arg(long = "dry-run", help = "print the diff without writing")]
        dry_run: bool,
        #[arg(long, short, help = "skip confirmation prompts")]
        yes: bool,
    },
    #[command(about = "Print the config snippet for one harness")]
    Show {
        #[command(flatten)]
        target: Target,
        #[arg(long, help = "print the snippet as JSON")]
        json: bool,
    },
    #[command(about = "Verify that installed entries can start the MCP server")]
    Verify {
        #[command(flatten)]
        target: Target,
    },
}

pub fn workspace_root(path: &str) -> String {
    let start = Path::new(path);
    start.ancestors().find(|dir| dir.join(".git").exists()).unwrap_or(start).display().to_string()
}

pub fn default_project(project: &str) -> String {
    if !project.is_empty() {
        return project.to_owned();
    }
    jk_mcp::default_workspace_path().map(|p| workspace_root(&p)).unwrap_or_default()
}

fn detected() -> Vec<String> {
    harnesses().into_iter().filter(|h| h.tier == 1 && jk_integrate::detect(h).detected).map(|h| h.id.to_owned()).collect()
}

fn canonical(names: &[String]) -> (Vec<String>, usize) {
    let mut out: Vec<String> = Vec::new();
    let mut failed = 0;
    for name in names {
        let id = canonical_id(name);
        if lookup(&id).is_none() {
            println!("unknown agent {name:?}; run jack-ketch integrate list");
            failed += 1;
        } else if !out.contains(&id) {
            out.push(id);
        }
    }
    (out, failed)
}

struct Resolved {
    scope: Scope,
    project: String,
    agents: Vec<String>,
    failed: usize,
}

fn resolve(target: &Target) -> Result<Resolved, String> {
    let scope = Scope::parse(&target.scope)?;
    let project = default_project(&target.project);
    let names = if target.detected { detected() } else { target.agents.clone() };
    let (agents, failed) = canonical(&names);
    if scope != Scope::User && project.is_empty() && !agents.is_empty() {
        return Err(format!("--project is required for {scope} scope"));
    }
    Ok(Resolved { scope, project, agents, failed })
}

fn print_diff(diff: &str) {
    let color = std::io::stdout().is_terminal();
    for line in diff.trim_end_matches('\n').lines() {
        match (color, line.chars().next()) {
            (true, Some('+')) => println!("\x1b[32m{line}\x1b[0m"),
            (true, Some('-')) => println!("\x1b[31m{line}\x1b[0m"),
            _ => println!("{line}"),
        }
    }
}

fn confirm(question: &str) -> Result<bool, String> {
    print!("{question} [Y/n] ");
    std::io::stdout().flush().map_err(|err| err.to_string())?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer).map_err(|err| err.to_string())?;
    Ok(!matches!(answer.trim().to_lowercase().as_str(), "n" | "no"))
}

fn summary(changes: &[Change]) -> (String, String, bool) {
    let path = changes.first().map(|c| c.path.clone()).unwrap_or_default();
    let backup = changes.iter().find(|c| !c.backup.is_empty()).map(|c| c.backup.clone()).unwrap_or_default();
    (path, backup, changes.iter().any(|c| c.changed))
}

fn scope_word(report: &jk_integrate::HarnessReport, scope: Scope) -> &'static str {
    match report.scopes.iter().find(|s| s.scope == scope).map(|s| s.status.as_str()) {
        Some("installed") => "connected",
        Some("outdated") => "update",
        Some("broken") => "broken",
        Some("absent") => "-",
        _ => "n/a",
    }
}

fn list(all: bool, json: bool, project: &str) -> Result<(), String> {
    let reports = jk_integrate::report_all(&default_project(project));
    if json {
        println!("{}", serde_json::to_string(&reports).map_err(|err| err.to_string())?);
        return Ok(());
    }
    println!("{:<15} {:<26} {:<16} {:<10} {:<10} {:<10} INSTRUCTIONS", "AGENT", "NAME", "DETECTED", "USER", "PROJECT", "LOCAL");
    for report in &reports {
        if !all && report.tier != 1 && !report.detection.detected {
            continue;
        }
        let detected = if report.detection.detected { format!("yes {}", report.detection.version).trim().to_owned() } else { "-".into() };
        let instructions = match &report.instructions {
            None => "n/a",
            Some(i) if !i.installed => "-",
            Some(i) if !i.up_to_date => "update",
            Some(_) => "added",
        };
        println!(
            "{:<15} {:<26} {:<16} {:<10} {:<10} {:<10} {instructions}",
            report.id,
            report.display_name,
            detected,
            scope_word(report, Scope::User),
            scope_word(report, Scope::Project),
            scope_word(report, Scope::Local)
        );
    }
    Ok(())
}

fn change(target: &Target, dry_run: bool, yes: bool, command: &str, json: bool, remove: bool) -> Result<(), String> {
    let resolved = resolve(target)?;
    if resolved.agents.is_empty() {
        return Err(if resolved.failed > 0 {
            format!("{} of {} agents failed", resolved.failed, target.agents.len())
        } else {
            "no agents given (pass agent names or --detected)".into()
        });
    }
    let options = Options { project_dir: resolved.project.clone(), command: command.to_owned() };
    let total = resolved.agents.len() + resolved.failed;
    let mut failed = resolved.failed;
    let mut results = Vec::new();
    let interactive = std::io::stdin().is_terminal() && !yes;
    for id in &resolved.agents {
        let Some(harness) = lookup(id) else { continue };
        let mut result = serde_json::json!({"agent": id});
        let planned = match jk_integrate::plan(id, resolved.scope, &options, remove) {
            Ok(planned) => planned,
            Err(err) => {
                println!("[FAIL] {id}: {err}");
                result["error"] = err.into();
                results.push(result);
                failed += 1;
                continue;
            }
        };
        if !json {
            planned.iter().filter(|c| !c.diff.is_empty()).for_each(|c| print_diff(&c.diff));
        }
        if dry_run || (interactive && !confirm("Apply these changes?")?) {
            if !dry_run {
                println!("skipped {id}");
            }
            results.push(result);
            continue;
        }
        match jk_integrate::apply(id, resolved.scope, &options, remove) {
            Err(err) => {
                println!("[FAIL] {id}: {err}");
                result["error"] = err.into();
                failed += 1;
            }
            Ok(changes) => {
                let (path, backup, changed) = summary(&changes);
                result["path"] = path.clone().into();
                result["backup"] = backup.clone().into();
                result["changed"] = changed.into();
                if !json {
                    match (remove, changed) {
                        (false, _) => {
                            println!("connected {} → {path}", harness.display_name);
                            if !backup.is_empty() {
                                println!("  backup: {backup}");
                            }
                            if !harness.restart_hint.is_empty() {
                                println!("  next: {}", harness.restart_hint);
                            }
                        }
                        (true, true) => println!("removed {} from {path}", harness.display_name),
                        (true, false) => println!("not configured: {path}"),
                    }
                }
            }
        }
        results.push(result);
    }
    if json {
        println!("{}", serde_json::Value::Array(results));
    }
    if failed > 0 { Err(format!("{failed} of {total} agents failed")) } else { Ok(()) }
}

fn show(target: &Target, json: bool) -> Result<(), String> {
    let resolved = resolve(target)?;
    if resolved.agents.len() != 1 {
        return Err(format!(
            "usage: jack-ketch integrate show <agent> (got {} agent(s), want exactly one)",
            resolved.agents.len() + resolved.failed
        ));
    }
    let snippet =
        jk_integrate::snippet(&resolved.agents[0], resolved.scope, &Options { project_dir: resolved.project, command: String::new() })?;
    if json {
        println!("{}", serde_json::to_string(&snippet).map_err(|err| err.to_string())?);
        return Ok(());
    }
    if !snippet.path.is_empty() {
        println!("Path: {}", snippet.path);
    }
    println!("{}", snippet.text.trim_end_matches('\n'));
    for (label, value) in [("CLI", snippet.cli.as_str()), ("Deeplink", snippet.deeplink.as_str()), ("Steps", snippet.steps)] {
        if !value.is_empty() {
            println!("{label}: {value}");
        }
    }
    Ok(())
}

fn verify(target: &Target) -> Result<(), String> {
    let mut resolved = resolve(target)?;
    if resolved.agents.is_empty() {
        let (agents, failed) = canonical(&detected());
        resolved.agents = agents;
        resolved.failed += failed;
    }
    if resolved.agents.is_empty() {
        return Err("no agents to verify (pass agent names or --detected)".into());
    }
    let options = Options { project_dir: resolved.project.clone(), command: String::new() };
    let mut failed = resolved.failed;
    for id in &resolved.agents {
        match jk_integrate::verify(id, resolved.scope, &options) {
            Err(err) => {
                println!("[FAIL] {id}: {err}");
                failed += 1;
            }
            Ok(checks) => {
                for check in &checks {
                    println!("[{}] {id} {}: {}", if check.ok { "ok" } else { "FAIL" }, check.name, check.detail);
                }
                if checks.is_empty() || checks.iter().any(|c| !c.ok) {
                    failed += 1;
                }
            }
        }
    }
    if failed > 0 { Err(format!("{failed} of {} agents failed", resolved.agents.len() + resolved.failed)) } else { Ok(()) }
}

pub fn run(args: IntegrateArgs) -> Result<(), String> {
    match args.command.unwrap_or(IntegrateCommand::List { all: false, json: false, project: String::new() }) {
        IntegrateCommand::List { all, json, project } => list(all, json, &project),
        IntegrateCommand::Install { target, dry_run, yes, command, json } => change(&target, dry_run, yes, &command, json, false),
        IntegrateCommand::Remove { target, dry_run, yes } => change(&target, dry_run, yes, "", false, true),
        IntegrateCommand::Show { target, json } => show(&target, json),
        IntegrateCommand::Verify { target } => verify(&target),
    }
}
