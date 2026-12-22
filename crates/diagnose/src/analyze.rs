use std::collections::{BTreeMap, HashMap, HashSet};

use jk_proto::api::{Diagnosis, Issue, MissingEnvVar, SuggestedFix};
use regex::Regex;

use crate::fixes::ProjectFiles;
use crate::text::{groups, re, strip_ansi, truncate};

pub const CAT_NONE: &str = "none";
pub const CAT_PORT_IN_USE: &str = "port_in_use";
pub const CAT_MISSING_ENV: &str = "missing_env";
pub const CAT_INVALID_CREDS: &str = "invalid_credentials";
pub const CAT_SERVICE_DOWN: &str = "service_unreachable";
pub const CAT_MIGRATION: &str = "migration_pending";
pub const CAT_MISSING_DEP: &str = "missing_dependency";
pub const CAT_MISSING_TOOL: &str = "missing_tool";
pub const CAT_TOOLCHAIN: &str = "toolchain_version";
pub const CAT_PERMISSION: &str = "permission";
pub const CAT_MISSING_FILE: &str = "missing_file";
pub const CAT_OUT_OF_MEMORY: &str = "out_of_memory";
pub const CAT_CODE_ERROR: &str = "code_error";
pub const CAT_START_FAILED: &str = "start_failed";
pub const CAT_UNKNOWN: &str = "unknown";

pub const ACTOR_USER: &str = "user";
pub const ACTOR_AGENT: &str = "agent";
pub const ACTOR_AGENT_APPROVAL: &str = "agent_with_approval";

const MAX_EVIDENCE: usize = 6;

const PRIORITY: [&str; 13] = [
    CAT_START_FAILED,
    CAT_PORT_IN_USE,
    CAT_MISSING_ENV,
    CAT_INVALID_CREDS,
    CAT_SERVICE_DOWN,
    CAT_MIGRATION,
    CAT_MISSING_DEP,
    CAT_MISSING_TOOL,
    CAT_TOOLCHAIN,
    CAT_PERMISSION,
    CAT_MISSING_FILE,
    CAT_OUT_OF_MEMORY,
    CAT_CODE_ERROR,
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Line {
    pub stream: String,
    pub text: String,
}

pub type PortOwner<'a> = &'a dyn Fn(u16) -> String;

#[derive(Default)]
pub struct Input<'a> {
    pub process_id: String,
    pub status: String,
    pub exit_code: Option<i32>,
    pub health: String,
    pub command: String,
    pub args: Vec<String>,
    pub workdir: String,
    pub project_dir: String,
    pub profile: String,
    pub app: String,
    pub mode: String,
    pub lines: Vec<Line>,
    pub env: Vec<String>,
    pub env_files: Vec<String>,
    pub start_error: String,
    pub oom_killed: bool,
    pub port_owner: Option<PortOwner<'a>>,
    pub service_apps: BTreeMap<String, String>,
}

#[derive(Clone, Debug)]
pub(crate) struct Hit {
    pub(crate) line: String,
    pub(crate) groups: Vec<String>,
}

impl Hit {
    pub(crate) fn first_group(&self) -> &str {
        self.groups.iter().find(|group| !group.is_empty()).map_or("", String::as_str)
    }
}

pub(crate) struct Analysis<'a> {
    pub(crate) input: &'a Input<'a>,
    pub(crate) files: ProjectFiles,
    hits: HashMap<&'static str, Vec<Hit>>,
    pub(crate) env_keys: HashSet<String>,
}

struct Rule {
    category: &'static str,
    pattern: &'static Regex,
}

fn rules() -> &'static [Rule] {
    static RULES: std::sync::LazyLock<Vec<Rule>> = std::sync::LazyLock::new(|| {
        let rule = |category, pattern| Rule { category, pattern };
        vec![
            rule(CAT_PORT_IN_USE, re!(r"EADDRINUSE[^\n]*?:(\d{2,5})\b")),
            rule(CAT_PORT_IN_USE, re!(r"(?i)address already in use[^\n]*?:(\d{2,5})\b")),
            rule(CAT_PORT_IN_USE, re!(r"(?i)bind(?:ing)?[^\n]*?:(\d{2,5})[^\n]*address already in use")),
            rule(CAT_PORT_IN_USE, re!(r"(?i)\bport (\d{2,5}) (?:is )?(?:already )?(?:in use|being used|taken)")),
            rule(CAT_PORT_IN_USE, re!(r"(?i)port (\d{2,5}) was already in use")),
            rule(CAT_PORT_IN_USE, re!(r"(?i)(address already in use|port is already allocated|EADDRINUSE)")),
            rule(
                CAT_MISSING_ENV,
                re!(r#"(?i)missing (?:required )?env(?:ironment)?[ _-]?var(?:iable)?s?[: ]+["'\x60]?([A-Z][A-Z0-9_]{1,})"#),
            ),
            rule(
                CAT_MISSING_ENV,
                re!(
                    r#"(?i)env(?:ironment)? var(?:iable)? ["'\x60]?([A-Z][A-Z0-9_]{1,})["'\x60]? (?:is )?(?:not set|not defined|missing|required|undefined|empty)"#
                ),
            ),
            rule(CAT_MISSING_ENV, re!(r"\b([A-Z][A-Z0-9_]{2,}) (?:is|must be) (?:not set|required|missing|undefined|not defined|set)\b")),
            rule(CAT_MISSING_ENV, re!(r"Environment variable not found: ([A-Z][A-Z0-9_]+)")),
            rule(CAT_MISSING_ENV, re!(r"required key ([A-Z][A-Z0-9_]+) missing value")),
            rule(CAT_MISSING_ENV, re!(r#"required environment variable "([A-Z][A-Z0-9_]+)" is not set"#)),
            rule(CAT_MISSING_ENV, re!(r"(?i)set the ([A-Z][A-Z0-9_]+) environment variable")),
            rule(CAT_MISSING_ENV, re!(r#"os\.environ\[['"]([A-Z][A-Z0-9_]+)['"]\]"#)),
            rule(CAT_MISSING_ENV, re!(r"^KeyError: '([A-Z][A-Z0-9_]{2,})'")),
            rule(CAT_MISSING_ENV, re!(r"Could not resolve placeholder '([A-Za-z0-9_.-]+)'")),
            rule(CAT_MISSING_ENV, re!(r#"["']?([A-Z][A-Z0-9_]{2,})["']?\s*:\s*\[\s*['"](?:Required|Invalid[^'"]*)['"]"#)),
            rule(CAT_MISSING_ENV, re!(r"(?i)(Invalid environment variables|ImproperlyConfigured|ConfigError: missing)")),
            rule(CAT_INVALID_CREDS, re!(r#"(?i)password authentication failed for user "?([\w.-]+)"#)),
            rule(CAT_INVALID_CREDS, re!(r"(?i)Access denied for user '([^']+)'")),
            rule(
                CAT_INVALID_CREDS,
                re!(
                    r"(?i)(WRONGPASS|NOAUTH Authentication required|SASL authentication failed|Authentication failed|invalid api[ _-]?key|invalid (?:access )?token|incorrect api key|invalid credentials|InvalidClientTokenId|SignatureDoesNotMatch|401 Unauthorized)"
                ),
            ),
            rule(CAT_SERVICE_DOWN, re!(r"ECONNREFUSED\s+\[?([\w.:-]+?)\]?:(\d{2,5})\b")),
            rule(CAT_SERVICE_DOWN, re!(r"dial tcp \[?([\w.:-]+?)\]?:(\d{2,5}): connect: connection refused")),
            rule(CAT_SERVICE_DOWN, re!(r#"(?i)connection to server at "([^"]+)"[^\n]*?port (\d{2,5}) failed"#)),
            rule(CAT_SERVICE_DOWN, re!(r#"(?i)is the server running on host "([^"]+)"[^\n]*?port (\d{2,5})"#)),
            rule(CAT_SERVICE_DOWN, re!(r"(?i)Can't connect to (?:local )?MySQL server on '([^':]+)(?::(\d+))?'")),
            rule(CAT_SERVICE_DOWN, re!(r"(?i)Redis connection to ([\w.-]+):(\d{2,5}) failed")),
            rule(CAT_SERVICE_DOWN, re!(r"(?i)Error \d+ connecting to ([\w.-]+):(\d{2,5})")),
            rule(CAT_SERVICE_DOWN, re!(r"(?i)connect(?:ion)? refused[^\n]*?\b([\w.-]+):(\d{2,5})\b")),
            rule(CAT_SERVICE_DOWN, re!(r"getaddrinfo (?:ENOTFOUND|EAI_AGAIN) ([\w.-]+)")),
            rule(
                CAT_SERVICE_DOWN,
                re!(
                    r"(?i)(could not connect to server|MongoServerSelectionError|ServerSelectionTimeoutError|Connection refused|ECONNREFUSED)"
                ),
            ),
            rule(CAT_MIGRATION, re!(r#"relation "([\w.]+)" does not exist"#)),
            rule(CAT_MIGRATION, re!(r"no such table: ([\w.]+)")),
            rule(CAT_MIGRATION, re!(r"Table '([^']+)' doesn't exist")),
            rule(CAT_MIGRATION, re!(r#"The table [\x60"']?([\w.]+)[\x60"']? does not exist in the current database"#)),
            rule(
                CAT_MIGRATION,
                re!(
                    r"(?i)(you have \d+ unapplied migration|pending migrations?|migrations? (?:are )?pending|ActiveRecord::PendingMigrationError|database schema is not empty|run .{0,20}migrate)"
                ),
            ),
            rule(CAT_MISSING_DEP, re!(r"Cannot find module '([^']+)'")),
            rule(CAT_MISSING_DEP, re!(r"Cannot find package '([^']+)'")),
            rule(CAT_MISSING_DEP, re!(r"Module not found: (?:Error: )?Can't resolve '([^']+)'")),
            rule(CAT_MISSING_DEP, re!(r#"Failed to resolve import "([^"]+)""#)),
            rule(CAT_MISSING_DEP, re!(r"ModuleNotFoundError: No module named '([^']+)'")),
            rule(CAT_MISSING_DEP, re!(r"ImportError: No module named '?([\w.]+)")),
            rule(CAT_MISSING_DEP, re!(r"no required module provides package ([^\s;]+)")),
            rule(CAT_MISSING_DEP, re!(r"missing go\.sum entry for module providing package ([^\s;(]+)")),
            rule(CAT_MISSING_DEP, re!(r#"cannot find package "([^"]+)""#)),
            rule(CAT_MISSING_DEP, re!(r"(?i)Could not find gem '([^']+)'")),
            rule(
                CAT_MISSING_DEP,
                re!(
                    r"(Bundler::GemNotFound|Could not resolve dependencies|Could not find artifact|Could not resolve all (?:files|dependencies)|vendor/autoload\.php|go: updates to go\.mod needed|Run .?npm install|Run .?yarn install|Run .?pnpm install)"
                ),
            ),
            rule(CAT_MISSING_TOOL, re!(r#"exec: "([^"]+)": executable file not found"#)),
            rule(CAT_MISSING_TOOL, re!(r"sh: \d+: ([\w.@/-]+): not found")),
            rule(CAT_MISSING_TOOL, re!(r"(?:^|\s)([\w.@/-]+): command not found")),
            rule(CAT_MISSING_TOOL, re!(r"spawn ([\w.@/-]+) ENOENT")),
            rule(CAT_MISSING_TOOL, re!(r"'([\w.-]+)' is not recognized as an internal or external command")),
            rule(CAT_MISSING_TOOL, re!(r"fork/exec ([^:]+): no such file or directory")),
            rule(CAT_TOOLCHAIN, re!(r#"The engine "(\w+)" is incompatible with this module\. Expected version "([^"]+)"\. Got "([^"]+)""#)),
            rule(CAT_TOOLCHAIN, re!(r"(?i)You are using Node\.js ([\d.]+)\.[^\n]*requires Node\.js(?: version)? ([^\s,.]+(?:\.[\dx]+)*)")),
            rule(CAT_TOOLCHAIN, re!(r"go\.mod requires go >= ([\d.]+) \(running go ([\d.]+)")),
            rule(CAT_TOOLCHAIN, re!(r"(?i)requires a different Python: ([\d.]+) not in '([^']+)'")),
            rule(CAT_TOOLCHAIN, re!(r"UnsupportedClassVersionError")),
            rule(
                CAT_TOOLCHAIN,
                re!(
                    r"(?i)(unsupported engine|requires node(?:\.js)? (?:version )?[>=~^]+ ?[\d.]+|python [\d.]+ or (?:higher|newer) is required)"
                ),
            ),
            rule(CAT_PERMISSION, re!(r"listen EACCES: permission denied [\w.:\[\]]*:(\d+)")),
            rule(CAT_PERMISSION, re!(r"EACCES: permission denied, \w+ '([^']+)'")),
            rule(CAT_PERMISSION, re!(r"PermissionError: \[Errno 13\] Permission denied: '([^']+)'")),
            rule(CAT_PERMISSION, re!(r"open ([^:]+): permission denied")),
            rule(CAT_PERMISSION, re!(r"(?i)(permission denied|operation not permitted|EACCES|EPERM)")),
            rule(CAT_MISSING_FILE, re!(r"ENOENT: no such file or directory, \w+ '([^']+)'")),
            rule(CAT_MISSING_FILE, re!(r"FileNotFoundError: \[Errno 2\] No such file or directory: '([^']+)'")),
            rule(CAT_MISSING_FILE, re!(r"open ([^:\s]+): no such file or directory")),
            rule(
                CAT_OUT_OF_MEMORY,
                re!(
                    r"(JavaScript heap out of memory|Reached heap limit|java\.lang\.OutOfMemoryError|^MemoryError|fatal error: runtime: out of memory|Cannot allocate memory)"
                ),
            ),
            rule(CAT_CODE_ERROR, re!(r"APPLICATION FAILED TO START")),
            rule(CAT_CODE_ERROR, re!(r"^([\w./-]+\.go):(\d+):(\d+): (.+)$")),
            rule(
                CAT_CODE_ERROR,
                re!(r"([\w./@-]+\.(?:tsx?|jsx?|mjs|cjs|vue|svelte))[:(](\d+)[:,](\d+)\)?:? (?:- )?error(?: TS\d+)?:? (.+)"),
            ),
            rule(CAT_CODE_ERROR, re!(r"error TS(\d+): (.+)")),
            rule(CAT_CODE_ERROR, re!(r#"File "([^"]+)", line (\d+)"#)),
            rule(
                CAT_CODE_ERROR,
                re!(
                    r"^(?:Uncaught )?(SyntaxError|TypeError|ReferenceError|RangeError|IndentationError|NameError|AttributeError|ValueError|ImportError|RuntimeError|AssertionError|ZeroDivisionError|NullPointerException|IllegalStateException|IllegalArgumentException)\b:?(.*)$"
                ),
            ),
            rule(CAT_CODE_ERROR, re!(r"^panic: (.+)$")),
            rule(CAT_CODE_ERROR, re!(r"error\[E\d+\]: (.+)")),
            rule(
                CAT_CODE_ERROR,
                re!(
                    r#"(Failed to compile|Build failed|Compilation failed|ERROR in |✘ \[ERROR\]|Traceback \(most recent call last\)|Exception in thread "main")"#
                ),
            ),
        ]
    });
    &RULES
}

pub fn analyze(input: &Input<'_>) -> Diagnosis {
    let mut analysis = Analysis {
        input,
        files: ProjectFiles::new(&input.workdir, &input.project_dir),
        hits: HashMap::new(),
        env_keys: input
            .env
            .iter()
            .filter_map(|kv| kv.split_once('='))
            .filter(|(_, value)| !value.trim().is_empty())
            .map(|(key, _)| key.to_owned())
            .collect(),
    };
    let lines: Vec<Line> = input
        .lines
        .iter()
        .map(|line| Line { stream: line.stream.clone(), text: strip_ansi(&line.text).trim_end_matches('\r').to_owned() })
        .filter(|line| !line.text.trim().is_empty())
        .collect();
    if !input.start_error.is_empty() {
        analysis.add(CAT_START_FAILED, Hit { line: input.start_error.clone(), groups: Vec::new() });
        for rule in rules() {
            if ![CAT_MISSING_TOOL, CAT_MISSING_FILE, CAT_PERMISSION].contains(&rule.category) {
                continue;
            }
            if let Some(m) = groups(rule.pattern, &input.start_error) {
                analysis.add(rule.category, Hit { line: input.start_error.clone(), groups: m[1..].to_vec() });
            }
        }
    }
    for line in &lines {
        let trimmed = line.text.trim();
        for rule in rules() {
            let Some(m) = groups(rule.pattern, trimmed).or_else(|| groups(rule.pattern, &line.text)) else { continue };
            analysis.add(rule.category, Hit { line: trimmed.to_owned(), groups: m[1..].to_vec() });
        }
    }
    analysis.scan_pydantic(&lines);
    let killed = input.exit_code == Some(137)
        && analysis.hits.get(CAT_OUT_OF_MEMORY).is_none_or(Vec::is_empty)
        && input.status.to_lowercase().contains("crash");
    if input.oom_killed || killed {
        analysis.add(CAT_OUT_OF_MEMORY, Hit { line: "process was killed (exit 137 / OOM)".into(), groups: Vec::new() });
    }
    analysis.build(&lines)
}

impl Analysis<'_> {
    fn add(&mut self, category: &'static str, hit: Hit) {
        let hits = self.hits.entry(category).or_default();
        if hits.iter().any(|prev| prev.line == hit.line) {
            return;
        }
        hits.push(hit);
    }

    fn scan_pydantic(&mut self, lines: &[Line]) {
        let header = re!(r"validation errors? for (\w*(?:Settings|Config|Env)\w*)");
        let field = re!(r"^([a-z_][a-z0-9_]*)$");
        let missing = re!(r"^\s*Field required");
        let mut in_block = false;
        for (index, line) in lines.iter().enumerate() {
            let t = line.text.trim();
            if header.is_match(t) {
                in_block = true;
                continue;
            }
            if in_block && field.is_match(t) && lines.get(index + 1).is_some_and(|next| missing.is_match(&next.text)) {
                self.add(CAT_MISSING_ENV, Hit { line: format!("{t}: Field required"), groups: vec![t.to_uppercase()] });
            }
        }
    }

    fn failing(&self) -> bool {
        match self.input.status.to_lowercase().as_str() {
            "failed" | "crashed" => true,
            "exited" | "stopped" => self.input.exit_code.is_some_and(|code| code != 0),
            _ => self.input.health == "unhealthy" || !self.input.start_error.is_empty(),
        }
    }

    fn build(&self, lines: &[Line]) -> Diagnosis {
        let mut diagnosis = Diagnosis {
            process_id: self.input.process_id.clone(),
            status: self.input.status.clone(),
            exit_code: self.input.exit_code,
            failing: self.failing(),
            tail: tail(lines, 15),
            env_files: self.input.env_files.clone(),
            ..Diagnosis::default()
        };
        let mut issues = Vec::new();
        for category in PRIORITY {
            let Some(hits) = self.hits.get(category).filter(|hits| !hits.is_empty()) else { continue };
            if let Some(issue) = self.issue(category, hits, &mut diagnosis) {
                issues.push(issue);
            }
        }
        if issues.is_empty() {
            let missing = self.example_gaps(&[]);
            if !missing.is_empty() && diagnosis.failing {
                issues.push(self.env_issue(&[], &missing, true));
                diagnosis.missing_env = missing;
            }
        }
        if issues.is_empty() {
            if !diagnosis.failing {
                diagnosis.category = CAT_NONE.into();
                diagnosis.actor = ACTOR_AGENT.into();
                diagnosis.summary = "No failure detected in the recent output.".into();
                diagnosis.guidance =
                    "Nothing to fix. If the user reported a problem, reproduce it (probe the endpoint) and read get_logs around the request.".into();
                return diagnosis;
            }
            let mut evidence = error_lines(lines, MAX_EVIDENCE);
            if evidence.is_empty() {
                evidence = tail(lines, 5);
            }
            let summary = match self.input.exit_code {
                Some(code) => format!("The process exited with code {code} without a recognised error pattern."),
                None => "The process failed without a recognised error pattern.".into(),
            };
            issues.push(Issue {
                category: CAT_UNKNOWN.into(),
                actor: ACTOR_AGENT.into(),
                summary,
                evidence,
                steps: vec![
                    "Read the evidence and tail lines, find the first real error (not the last stack frame).".into(),
                    "Fix the cause, then restart_process and wait_for_log(ready=true).".into(),
                ],
                fixes: Vec::new(),
            });
        }
        diagnosis.category = issues[0].category.clone();
        diagnosis.actor = issues[0].actor.clone();
        diagnosis.summary = issues[0].summary.clone();
        diagnosis.guidance = guidance(&issues);
        diagnosis.issues = issues;
        diagnosis
    }

    fn issue(&self, category: &str, hits: &[Hit], diagnosis: &mut Diagnosis) -> Option<Issue> {
        Some(match category {
            CAT_START_FAILED => Issue {
                category: category.into(),
                actor: ACTOR_AGENT.into(),
                summary: format!("The process could not be started: {}", hits[0].line),
                evidence: evidence(hits),
                steps: vec![
                    "Check the command, workdir and env file paths in the start request or app config.".into(),
                    "Fix them and start again.".into(),
                ],
                fixes: Vec::new(),
            },
            CAT_PORT_IN_USE => self.port_issue(hits),
            CAT_MISSING_ENV => {
                let keys = env_keys_from(hits);
                let missing = self.example_gaps(&keys);
                let issue = self.env_issue(hits, &missing, false);
                diagnosis.missing_env = missing;
                issue
            }
            CAT_INVALID_CREDS => self.creds_issue(hits),
            CAT_SERVICE_DOWN => {
                let (issue, service) = self.service_issue(hits);
                diagnosis.service = Some(service);
                issue
            }
            CAT_MIGRATION => self.migration_issue(hits),
            CAT_MISSING_DEP => self.dep_issue(hits)?,
            CAT_MISSING_TOOL => self.tool_issue(hits),
            CAT_TOOLCHAIN => self.toolchain_issue(hits),
            CAT_PERMISSION => self.permission_issue(hits),
            CAT_MISSING_FILE => self.file_issue(hits),
            CAT_OUT_OF_MEMORY => Issue {
                category: category.into(),
                actor: ACTOR_AGENT.into(),
                summary: "The process ran out of memory.".into(),
                evidence: evidence(hits),
                steps: vec![
                    "Look for runaway loops or very large inputs first.".into(),
                    "For Node, raise the heap: start with env NODE_OPTIONS=--max-old-space-size=4096.".into(),
                    "If the app declares limits.memory, raise it in the project config.".into(),
                ],
                fixes: vec![fix("env", "Raise the Node heap for this run", "NODE_OPTIONS=--max-old-space-size=4096", "", false)],
            },
            CAT_CODE_ERROR => code_issue(hits),
            _ => return None,
        })
    }

    fn port_issue(&self, hits: &[Hit]) -> Issue {
        let port = hits
            .iter()
            .find_map(|hit| hit.first_group().parse::<u16>().ok().filter(|port| *port > 0))
            .or_else(|| env_value(&self.input.env, "PORT").parse().ok())
            .unwrap_or(0);
        let owner = match (port, self.input.port_owner) {
            (port, Some(owner)) if port > 0 => owner(port),
            _ => String::new(),
        };
        let mut issue = Issue { category: CAT_PORT_IN_USE.into(), actor: ACTOR_AGENT.into(), evidence: evidence(hits), ..Issue::default() };
        if port > 0 && !owner.is_empty() {
            issue.summary = format!("Port {port} is already used by {owner}.");
            issue.steps = vec![
                format!(
                    "Another jack-ketch process ({owner}) already listens on {port}: if it is the same app, reuse it instead of starting a duplicate."
                ),
                "Otherwise stop the old one (stop_process) or start this one on a different port (env PORT=<free port>).".into(),
            ];
            issue.fixes = vec![fix("reuse", "Reuse the running process instead of starting a new one (list_processes)", "", "", false)];
        } else if port > 0 {
            issue.summary = format!("Port {port} is already in use by a process outside jack-ketch.");
            issue.steps = vec![
                format!("Find the owner: lsof -iTCP:{port} -sTCP:LISTEN (or ss -ltnp | grep :{port})."),
                "If it is a stale copy of this app, ask the user before killing it; otherwise run this app on another port (env PORT=<free port>).".into(),
            ];
            issue.fixes = vec![
                fix("command", "Show which process holds the port", &format!("lsof -iTCP:{port} -sTCP:LISTEN"), "", false),
                fix("env", "Start on a free port instead", "PORT=<free port>", "", false),
            ];
        } else {
            issue.summary = "The port this app wants is already in use.".into();
            issue.steps = vec![
                "Check list_processes for a running copy of this app and reuse it.".into(),
                "Or start on a different port (env PORT=<free port>).".into(),
            ];
        }
        issue
    }

    pub(crate) fn add_target(&self) -> String {
        self.input
            .env_files
            .iter()
            .rev()
            .find(|file| !file.is_empty() && !file.starts_with('('))
            .cloned()
            .unwrap_or_else(|| self.files.rel(".env"))
    }

    fn example_gaps(&self, focus: &[String]) -> Vec<MissingEnvVar> {
        let examples = self.files.env_examples();
        let target = self.add_target();
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for key in focus {
            seen.insert(key.clone());
            let mut var = MissingEnvVar { key: key.clone(), add_to: target.clone(), ..MissingEnvVar::default() };
            if let Some((example, entry)) = examples.iter().find_map(|example| example.entries.get(key).map(|entry| (example, entry))) {
                var.hint = entry.hint.clone();
                var.example = entry.value.clone();
                var.source = example.name.clone();
            }
            if self.env_keys.contains(key) {
                var.hint = format!("{} (currently set, but the app rejected its value)", var.hint).trim().to_owned();
            }
            out.push(var);
        }
        for example in &examples {
            for key in &example.order {
                if self.env_keys.contains(key) || !seen.insert(key.clone()) {
                    continue;
                }
                let entry = &example.entries[key];
                out.push(MissingEnvVar {
                    key: key.clone(),
                    hint: entry.hint.clone(),
                    example: entry.value.clone(),
                    source: example.name.clone(),
                    add_to: target.clone(),
                });
            }
        }
        out
    }

    fn env_issue(&self, hits: &[Hit], missing: &[MissingEnvVar], from_example_only: bool) -> Issue {
        let keys: Vec<String> = missing.iter().map(|var| var.key.clone()).collect();
        let summary = if from_example_only {
            format!("No clear error, but {} variable(s) from the env example are not set: {}.", keys.len(), limit_list(&keys, 8).join(", "))
        } else if !keys.is_empty() {
            format!("Required environment variable(s) are missing or invalid: {}.", limit_list(&keys, 8).join(", "))
        } else {
            "The app rejected its environment configuration.".into()
        };
        let target = self.add_target();
        let mut steps = Vec::new();
        if keys.is_empty() {
            steps.push(format!("Read the evidence lines to see which setting was rejected, then fix it in {target}."));
        } else {
            steps.push(format!("Open {target} and add: {}", limit_list(&keys, 12).join(", ")));
        }
        for var in missing {
            if steps.len() >= 8 {
                break;
            }
            let mut line = format!("  {}=", var.key);
            if !var.example.is_empty() {
                line.push_str(&format!("{}   (example value from {})", var.example, var.source));
            }
            if !var.hint.is_empty() {
                line.push_str(&format!("   # {}", var.hint));
            }
            steps.push(line);
        }
        if self.input.env_files.is_empty() {
            steps.push("This run loads no env file through jack-ketch. Either the app reads .env itself (dotenv), or restart with env_file / save the run with env_sources so the file is loaded.".into());
        } else {
            steps.push(format!("Env files loaded for this run (later wins): {}.", self.input.env_files.join(", ")));
        }
        steps.push("get_process_env(process_id) shows which value each key currently has and where it came from.".into());
        Issue {
            category: CAT_MISSING_ENV.into(),
            actor: ACTOR_USER.into(),
            summary,
            evidence: evidence(hits),
            steps,
            fixes: vec![fix("user_action", &format!("You add the missing values to {target}"), "", "", false)],
        }
    }

    fn creds_issue(&self, hits: &[Hit]) -> Issue {
        let mut keys: Vec<String> = self
            .input
            .env
            .iter()
            .map(|kv| kv.split_once('=').map_or(kv.as_str(), |(key, _)| key))
            .filter(|key| {
                let upper = key.to_uppercase();
                let sensitive = ["PASSWORD", "TOKEN", "API_KEY", "SECRET"].iter().any(|word| upper.contains(word))
                    || ["_URL", "_URI", "_DSN"].iter().any(|suffix| upper.ends_with(suffix));
                sensitive && !upper.starts_with("NPM_")
            })
            .map(str::to_owned)
            .collect();
        keys.sort();
        let mut steps = vec!["The service rejected the credentials this app sent. Ask the user to check the values (they may be expired, for another environment, or mistyped).".to_owned()];
        if !keys.is_empty() {
            steps.push(format!("Likely keys: {} — get_process_env shows which file each came from.", limit_list(&keys, 10).join(", ")));
        }
        if !self.input.env_files.is_empty() {
            steps.push(format!("Env files loaded for this run (later wins): {}.", self.input.env_files.join(", ")));
        }
        Issue {
            category: CAT_INVALID_CREDS.into(),
            actor: ACTOR_USER.into(),
            summary: "Authentication failed: the configured credentials were rejected.".into(),
            evidence: evidence(hits),
            steps,
            fixes: vec![fix("user_action", "You correct the credential values", "", "", false)],
        }
    }
}

fn code_issue(hits: &[Hit]) -> Issue {
    let mut summary = format!("The code failed at startup: {}", truncate(&hits[0].line, 200));
    if hits.iter().any(|hit| hit.line.contains("APPLICATION FAILED TO START")) {
        summary = "Spring Boot refused to start; the Description/Action block in the logs explains why.".into();
    }
    if let Some(hit) = hits.iter().rev().find(|hit| {
        let line = &hit.line;
        (line.contains("Error") || line.contains("error") || line.starts_with("panic:"))
            && !line.starts_with("Traceback")
            && !line.starts_with("File \"")
    }) {
        summary = format!("The code failed: {}", truncate(&hit.line, 240));
    }
    Issue {
        category: CAT_CODE_ERROR.into(),
        actor: ACTOR_AGENT.into(),
        summary,
        evidence: evidence(hits),
        steps: vec![
            "Open the file and line named in the evidence and fix the error.".into(),
            "restart_process, then wait_for_log(ready=true) or wait_for_exit for one-shot commands.".into(),
        ],
        fixes: Vec::new(),
    }
}

fn guidance(issues: &[Issue]) -> String {
    let mut out = match issues[0].actor.as_str() {
        ACTOR_USER => "Only the user can fix this (values or access you cannot know). Do not invent values or edit secrets yourself. Show the user the summary, the exact keys/files from steps and missing_env, and ask them to make the change. When they confirm, restart_process and wait_for_log(ready=true).",
        ACTOR_AGENT_APPROVAL => "You can fix this, but it installs or starts something (dependencies, containers, migrations). Ask the user for permission first, showing the exact commands from fixes. Run approved commands with your own shell (not start_process), then restart_process and wait_for_log(ready=true).",
        _ => "You can fix this yourself: change the code or config named in the evidence, then restart_process and wait_for_log(ready=true).",
    }
    .to_owned();
    if issues.len() > 1 {
        out.push_str(" Fix the first issue first; later issues are often consequences of it.");
    }
    out.push_str(" Once the process runs, the result carries save_suggestion: offer to save the working setup with save_run_config.");
    out
}

pub(crate) fn fix(kind: &str, description: &str, command: &str, workdir: &str, needs_approval: bool) -> SuggestedFix {
    SuggestedFix { kind: kind.into(), description: description.into(), command: command.into(), workdir: workdir.into(), needs_approval }
}

pub(crate) fn evidence(hits: &[Hit]) -> Vec<String> {
    let mut seen = HashSet::new();
    hits.iter().filter(|hit| seen.insert(hit.line.as_str())).take(MAX_EVIDENCE).map(|hit| truncate(&hit.line, 400)).collect()
}

fn tail(lines: &[Line], n: usize) -> Vec<String> {
    lines[lines.len().saturating_sub(n)..].iter().map(|line| truncate(&line.text, 400)).collect()
}

fn error_lines(lines: &[Line], n: usize) -> Vec<String> {
    let errorish = re!(
        r"(?i)(error|exception|fatal|failed|panic|traceback|refused|denied|not found|cannot|can't|unable|invalid|missing|EADDRINUSE|ECONNREFUSED|ENOENT|EACCES|killed)"
    );
    let mut out: Vec<String> =
        lines.iter().rev().filter(|line| errorish.is_match(&line.text)).take(n).map(|line| truncate(line.text.trim(), 400)).collect();
    out.reverse();
    out
}

pub(crate) fn env_value(env: &[String], key: &str) -> String {
    env.iter().rev().find_map(|kv| kv.split_once('=').filter(|(k, _)| *k == key).map(|(_, v)| v.to_owned())).unwrap_or_default()
}

pub(crate) fn upper_key() -> &'static Regex {
    re!(r"^[A-Z][A-Z0-9_]{1,}$")
}

fn env_keys_from(hits: &[Hit]) -> Vec<String> {
    const IGNORED: [&str; 14] =
        ["ERROR", "WARN", "INFO", "DEBUG", "FATAL", "TODO", "NOTE", "HTTP", "HTTPS", "URL", "API", "JSON", "THE", "NOT"];
    let mut seen = HashSet::new();
    let mut keys = Vec::new();
    for hit in hits {
        for group in &hit.groups {
            let mut key = group.trim().to_owned();
            if key.is_empty() {
                continue;
            }
            if key.contains('.') && !upper_key().is_match(&key) {
                key = key.replace(['.', '-'], "_").to_uppercase();
            }
            if !upper_key().is_match(&key) || IGNORED.contains(&key.as_str()) || !seen.insert(key.clone()) {
                continue;
            }
            keys.push(key);
        }
    }
    keys
}

pub(crate) fn limit_list(values: &[String], n: usize) -> Vec<String> {
    if values.len() <= n {
        return values.to_vec();
    }
    let mut out = values[..n].to_vec();
    out.push(format!("+{} more", values.len() - n));
    out
}
