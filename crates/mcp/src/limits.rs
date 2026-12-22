use std::sync::Mutex;

use serde_json::{Value, json};

pub const DEFAULT_MAX_WAIT_MS: u64 = 50_000;
pub const CLAMP_HINT: &str = "The process is still running: call {next} again to keep waiting.";

const WAITS: &[(&str, u64, u64)] = &[
    ("claude-code", 600_000, 600_000),
    ("claude-desktop", 50_000, 50_000),
    ("codex", 600_000, 50_000),
    ("gemini", 600_000, 540_000),
    ("qwen-code", 600_000, 540_000),
    ("cursor", 50_000, 50_000),
    ("vscode-copilot", 50_000, 50_000),
    ("copilot-cli", 50_000, 50_000),
    ("windsurf", 50_000, 50_000),
    ("zed", 50_000, 50_000),
    ("cline", 600_000, 50_000),
    ("roo", 290_000, 50_000),
    ("kilo", 50_000, 50_000),
    ("opencode", 50_000, 50_000),
    ("goose", 600_000, 270_000),
    ("kiro", 50_000, 50_000),
    ("amp", 50_000, 50_000),
    ("crush", 50_000, 50_000),
    ("junie", 50_000, 50_000),
    ("continue", 50_000, 50_000),
    ("augment", 50_000, 50_000),
    ("lmstudio", 50_000, 50_000),
];

const CLIENT_RULES: &[(&[&str], bool, &str)] = &[
    (&["claude-code", "claude code", "claudecode"], false, "claude-code"),
    (&["claude-ai", "claude desktop", "claude-desktop"], false, "claude-desktop"),
    (&["antigravity"], false, "antigravity"),
    (&["codex"], false, "codex"),
    (&["qwen"], false, "qwen-code"),
    (&["gemini"], false, "gemini"),
    (&["cursor"], false, "cursor"),
    (&["windsurf", "cascade", "codeium", "devin"], false, "windsurf"),
    (&["roo"], true, "roo"),
    (&["cline"], false, "cline"),
    (&["kilo"], false, "kilo"),
    (&["continue"], false, "continue"),
    (&["visual studio code", "vscode", "vs code"], false, "vscode-copilot"),
    (&["copilot"], false, "copilot-cli"),
    (&["zed"], true, "zed"),
    (&["opencode"], false, "opencode"),
    (&["goose"], false, "goose"),
    (&["kiro"], false, "kiro"),
    (&["amp"], true, "amp"),
    (&["crush"], false, "crush"),
    (&["junie"], false, "junie"),
    (&["jetbrains", "intellij", "pycharm", "webstorm", "goland", "rider", "phpstorm", "rubymine", "clion"], false, "jetbrains-ai"),
    (&["augment", "auggie"], false, "augment"),
    (&["factory", "droid"], false, "factory"),
    (&["lm studio", "lmstudio", "lm-studio"], false, "lmstudio"),
    (&["trae"], true, "trae"),
    (&["warp"], true, "warp"),
    (&["visual studio"], false, "visual-studio"),
];

const ENV_RULES: &[(&str, &str, &str)] = &[
    ("CLAUDECODE", "", "claude-code"),
    ("CLAUDE_CODE_ENTRYPOINT", "", "claude-code"),
    ("CODEX_THREAD_ID", "", "codex"),
    ("GEMINI_CLI", "", "gemini"),
    ("OPENCODE_CLIENT", "", "opencode"),
    ("CURSOR_AGENT", "", "cursor"),
    ("CURSOR_TRACE_ID", "", "cursor"),
    ("TERM_PROGRAM", "cursor", "cursor"),
];

pub fn harness_from_client(name: &str, title: &str) -> Option<&'static str> {
    let text = format!("{name} {title}").trim().to_lowercase();
    if text.is_empty() {
        return None;
    }
    let words: Vec<&str> = text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    CLIENT_RULES
        .iter()
        .find(|(tokens, word, _)| tokens.iter().any(|t| if *word { words.contains(t) } else { text.contains(t) }))
        .map(|(_, _, id)| *id)
}

pub fn harness_from_env() -> Option<&'static str> {
    ENV_RULES
        .iter()
        .find(|(key, value, _)| std::env::var(key).is_ok_and(|v| !v.is_empty() && (value.is_empty() || v.eq_ignore_ascii_case(value))))
        .map(|(_, _, id)| *id)
}

pub fn wait_limit(id: &str, explicit: bool) -> u64 {
    WAITS
        .iter()
        .find(|(name, _, _)| *name == id)
        .map_or(DEFAULT_MAX_WAIT_MS, |(_, installed, detected)| if explicit { *installed } else { *detected })
}

struct State {
    harness: String,
    source: &'static str,
    explicit: bool,
    override_ms: u64,
    client_name: String,
    client_version: String,
}

pub struct Limits(Mutex<State>);

impl Limits {
    pub fn new(harness: Option<String>, explicit: bool, override_ms: u64) -> Self {
        let (harness, source) = match harness.filter(|h| !h.is_empty()) {
            Some(h) if explicit => (h, "flag"),
            Some(h) => (h, "env"),
            None => harness_from_env().map_or(("unknown".to_owned(), "unknown"), |id| (id.to_owned(), "env")),
        };
        Self(Mutex::new(State { harness, source, explicit, override_ms, client_name: String::new(), client_version: String::new() }))
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn harness(&self) -> String {
        self.state().harness.clone()
    }

    pub fn max_wait(&self) -> u64 {
        let state = self.state();
        if state.override_ms > 0 { state.override_ms } else { wait_limit(&state.harness, state.explicit) }
    }

    pub fn observe(&self, name: &str, title: &str, version: &str) -> Option<String> {
        let mut state = self.state();
        name.clone_into(&mut state.client_name);
        version.clone_into(&mut state.client_version);
        if state.explicit {
            return None;
        }
        let id = harness_from_client(name, title)?;
        if id == state.harness {
            return None;
        }
        id.clone_into(&mut state.harness);
        state.source = "client";
        Some(id.to_owned())
    }

    pub fn clamp(&self, ms: u64) -> (u64, bool) {
        let ms = if ms == 0 { 30_000 } else { ms };
        let limit = self.max_wait();
        if limit > 0 && ms > limit { (limit, true) } else { (ms, false) }
    }

    pub fn snapshot(&self) -> Value {
        let max = self.max_wait();
        let state = self.state();
        json!({"harness": state.harness, "harnessSource": state.source, "clientName": state.client_name, "clientVersion": state.client_version, "maxWaitMs": max})
    }
}

pub fn clamp_hint(waited: u64, next: &str) -> String {
    format!("Waited {waited}ms, the per-call limit for this client. {}", CLAMP_HINT.replace("{next}", next))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clients_map_to_harnesses_and_wait_limits() {
        assert_eq!(harness_from_client("claude-code", ""), Some("claude-code"));
        assert_eq!(harness_from_client("Visual Studio Code", ""), Some("vscode-copilot"));
        assert_eq!(harness_from_client("zed-industries", ""), Some("zed"));
        assert_eq!(harness_from_client("amplifier", ""), None);
        assert_eq!(wait_limit("codex", true), 600_000);
        assert_eq!(wait_limit("codex", false), 50_000);
        assert_eq!(wait_limit("nobody", false), DEFAULT_MAX_WAIT_MS);
        let limits = Limits::new(Some("unknown".into()), false, 0);
        assert_eq!(limits.observe("claude-code", "", "2").as_deref(), Some("claude-code"));
        assert_eq!(limits.clamp(900_000), (600_000, true));
        assert_eq!(limits.clamp(0), (30_000, false));
        assert_eq!(Limits::new(Some("cursor".into()), true, 1234).clamp(5000), (1234, true));
    }
}
