use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};
use std::time::Duration;

use jk_config::Resolved;
use jk_events::EventKind;
use regex::Regex;
use serde_json::json;
use tokio::sync::watch;

use crate::workspace::WorkspaceRuntime;

const INTERVAL: Duration = Duration::from_secs(5);
const MAX_LINE: usize = 300;

struct Rule {
    pattern: String,
    regex: bool,
    message: String,
    compiled: Regex,
}

fn truncate(line: &str) -> String {
    match line.char_indices().nth(MAX_LINE) {
        Some((cut, _)) => format!("{}…", &line[..cut]),
        None => line.to_owned(),
    }
}

fn compile(resolved: &Resolved) -> Vec<Rule> {
    resolved
        .alerts
        .iter()
        .filter(|rule| !rule.pattern.is_empty())
        .filter_map(|rule| {
            let source = if rule.regex { rule.pattern.clone() } else { regex::escape(&rule.pattern) };
            Regex::new(&source).ok().map(|compiled| Rule {
                pattern: rule.pattern.clone(),
                regex: rule.regex,
                message: rule.message.clone(),
                compiled,
            })
        })
        .collect()
}

struct Scanner {
    rules: Vec<Rule>,
    cursors: HashMap<String, u64>,
    fired: HashSet<(String, String)>,
}

impl Scanner {
    fn scan(&mut self, workspace: &WorkspaceRuntime) {
        let Some(runtime) = workspace.loaded_runtime() else { return };
        for process in runtime.manager().list() {
            let id = process.id().to_owned();
            let from = self.cursors.get(&id).copied().unwrap_or(0);
            let mut next = from;
            for entry in process.logs().from(from) {
                next = next.max(entry.id + 1);
                for rule in &self.rules {
                    let key = (id.clone(), rule.pattern.clone());
                    if self.fired.contains(&key) {
                        continue;
                    }
                    let matched = rule.compiled.is_match(&entry.line) || (!rule.regex && entry.line.contains(&rule.pattern));
                    if !matched {
                        continue;
                    }
                    self.fired.insert(key);
                    let message = if rule.message.is_empty() { format!("pattern matched: {}", rule.pattern) } else { rule.message.clone() };
                    let payload = json!({"message": message, "line": truncate(&entry.line), "rule": rule.pattern});
                    runtime.manager().events().publish(EventKind::LogsAlert, &id, None, payload);
                }
            }
            self.cursors.insert(id, next);
        }
    }
}

pub fn start(workspace: &Arc<WorkspaceRuntime>, resolved: &Resolved, mut closing: watch::Receiver<bool>) {
    let rules = compile(resolved);
    if rules.is_empty() {
        return;
    }
    let weak: Weak<WorkspaceRuntime> = Arc::downgrade(workspace);
    let task = tokio::spawn(async move {
        let mut scanner = Scanner { rules, cursors: HashMap::new(), fired: HashSet::new() };
        let mut ticker = tokio::time::interval(INTERVAL);
        ticker.tick().await;
        loop {
            tokio::select! {
                _ = closing.changed() => return,
                _ = ticker.tick() => {
                    let Some(workspace) = weak.upgrade() else { return };
                    scanner.scan(&workspace);
                }
            }
        }
    });
    workspace.add_task(task);
}
