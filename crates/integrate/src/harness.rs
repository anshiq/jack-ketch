use std::fmt;

use serde::Serialize;

pub const SERVER_NAME: &str = "jack-ketch";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    User,
    Project,
    Local,
}

impl Scope {
    pub const ALL: [Self; 3] = [Self::User, Self::Project, Self::Local];

    pub fn parse(text: &str) -> Result<Self, String> {
        match text.trim().to_lowercase().as_str() {
            "" | "user" | "global" => Ok(Self::User),
            "project" | "workspace" => Ok(Self::Project),
            "local" => Ok(Self::Local),
            other => Err(format!("unknown scope {other:?} (want user, project or local)")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Project => "project",
            Self::Local => "local",
        }
    }
}

impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Json,
    Jsonc,
    Toml,
}

impl Format {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Jsonc => "jsonc",
            Self::Toml => "toml",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialect {
    Claude,
    Plain,
    TypedStdio,
    VsCode,
    Gemini,
    Codex,
    Zed,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PathSpec {
    pub all: &'static str,
    pub windows: &'static str,
    pub darwin: &'static str,
}

impl PathSpec {
    pub fn template(&self) -> &'static str {
        if cfg!(windows) && !self.windows.is_empty() {
            return self.windows;
        }
        if cfg!(target_os = "macos") && !self.darwin.is_empty() {
            return self.darwin;
        }
        self.all
    }
}

const fn p(all: &'static str) -> PathSpec {
    PathSpec { all, windows: "", darwin: "" }
}

const fn pw(all: &'static str, windows: &'static str) -> PathSpec {
    PathSpec { all, windows, darwin: "" }
}

#[derive(Clone, Debug)]
pub struct Target {
    pub paths: Vec<PathSpec>,
    pub format: Format,
    pub key_path: Vec<&'static str>,
    pub fanout: bool,
    pub portable: bool,
    pub note: &'static str,
}

impl Target {
    fn new(paths: Vec<PathSpec>, format: Format, key_path: &[&'static str]) -> Self {
        Self { paths, format, key_path: key_path.to_vec(), fanout: false, portable: false, note: "" }
    }

    fn portable(mut self) -> Self {
        self.portable = true;
        self
    }

    fn note(mut self, note: &'static str) -> Self {
        self.note = note;
        self
    }
}

#[derive(Clone, Debug)]
pub struct Harness {
    pub id: &'static str,
    pub display_name: &'static str,
    pub tier: u8,
    pub docs_url: &'static str,
    pub binaries: Vec<&'static str>,
    pub detect_paths: Vec<PathSpec>,
    pub scopes: Vec<(Scope, Target)>,
    pub dialect: Dialect,
    pub instructions: Vec<PathSpec>,
    pub restart_hint: &'static str,
    pub manual_steps: &'static str,
    pub installed_max_wait_ms: u64,
}

impl Harness {
    pub fn target(&self, scope: Scope) -> Option<&Target> {
        self.scopes.iter().find(|(s, _)| *s == scope).map(|(_, t)| t)
    }

    pub fn scope_list(&self) -> Vec<Scope> {
        Scope::ALL.into_iter().filter(|s| self.target(*s).is_some()).collect()
    }
}

pub fn harnesses() -> Vec<Harness> {
    let mcp = &["mcpServers"];
    vec![
        Harness {
            id: "claude-code",
            display_name: "Claude Code",
            tier: 1,
            docs_url: "https://code.claude.com/docs/en/mcp",
            binaries: vec!["claude"],
            detect_paths: vec![p("{home}/.claude"), p("{home}/.claude.json")],
            scopes: vec![
                (Scope::User, Target::new(vec![p("{home}/.claude.json")], Format::Json, mcp)),
                (
                    Scope::Project,
                    Target::new(vec![p("{project}/.mcp.json")], Format::Json, mcp)
                        .portable()
                        .note("Also read by VS Code and GitHub Copilot CLI. Claude Code asks once before trusting project servers."),
                ),
                (Scope::Local, Target::new(vec![p("{home}/.claude.json")], Format::Json, &["projects", "{project}", "mcpServers"])),
            ],
            dialect: Dialect::Claude,
            instructions: vec![p("{home}/.claude/CLAUDE.md")],
            restart_hint: "Run /mcp in Claude Code (or restart it) to connect jack-ketch.",
            manual_steps: "",
            installed_max_wait_ms: 600_000,
        },
        Harness {
            id: "claude-desktop",
            display_name: "Claude Desktop",
            tier: 1,
            docs_url: "https://modelcontextprotocol.io/docs/develop/connect-local-servers",
            binaries: vec![],
            detect_paths: vec![p("{appdata}/Claude"), PathSpec { all: "", windows: "", darwin: "/Applications/Claude.app" }],
            scopes: vec![(Scope::User, Target::new(vec![p("{appdata}/Claude/claude_desktop_config.json")], Format::Json, mcp))],
            dialect: Dialect::Plain,
            instructions: vec![],
            restart_hint: "Quit Claude Desktop completely and reopen it. Claude Desktop has no project folder: ask Claude to call set_workspace with your project path once per conversation.",
            manual_steps: "",
            installed_max_wait_ms: 50_000,
        },
        Harness {
            id: "codex",
            display_name: "Codex",
            tier: 1,
            docs_url: "https://developers.openai.com/codex/mcp",
            binaries: vec!["codex"],
            detect_paths: vec![p("{codex_home}")],
            scopes: vec![
                (Scope::User, Target::new(vec![p("{codex_home}/config.toml")], Format::Toml, &[])),
                (
                    Scope::Project,
                    Target::new(vec![p("{project}/.codex/config.toml")], Format::Toml, &[])
                        .portable()
                        .note("Codex reads project config only in trusted projects."),
                ),
            ],
            dialect: Dialect::Codex,
            instructions: vec![p("{codex_home}/AGENTS.md")],
            restart_hint: "Start a new Codex session; /mcp lists jack-ketch.",
            manual_steps: "",
            installed_max_wait_ms: 600_000,
        },
        Harness {
            id: "gemini",
            display_name: "Gemini CLI",
            tier: 1,
            docs_url: "https://geminicli.com/docs/tools/mcp-server",
            binaries: vec!["gemini"],
            detect_paths: vec![p("{home}/.gemini")],
            scopes: vec![
                (Scope::User, Target::new(vec![p("{home}/.gemini/settings.json")], Format::Jsonc, mcp)),
                (Scope::Project, Target::new(vec![p("{project}/.gemini/settings.json")], Format::Jsonc, mcp).portable()),
            ],
            dialect: Dialect::Gemini,
            instructions: vec![p("{home}/.gemini/GEMINI.md")],
            restart_hint: "Restart Gemini CLI or run /mcp refresh.",
            manual_steps: "",
            installed_max_wait_ms: 600_000,
        },
        Harness {
            id: "cursor",
            display_name: "Cursor",
            tier: 1,
            docs_url: "https://cursor.com/docs/context/mcp",
            binaries: vec!["cursor", "cursor-agent"],
            detect_paths: vec![p("{home}/.cursor")],
            scopes: vec![
                (Scope::User, Target::new(vec![p("{home}/.cursor/mcp.json")], Format::Json, mcp)),
                (Scope::Project, Target::new(vec![p("{project}/.cursor/mcp.json")], Format::Json, mcp).portable()),
            ],
            dialect: Dialect::TypedStdio,
            instructions: vec![],
            restart_hint: "Cursor reloads mcp.json automatically; enable jack-ketch under Settings → MCP if it is off.",
            manual_steps: "",
            installed_max_wait_ms: 50_000,
        },
        Harness {
            id: "vscode-copilot",
            display_name: "VS Code (GitHub Copilot)",
            tier: 1,
            docs_url: "https://code.visualstudio.com/docs/copilot/customization/mcp-servers",
            binaries: vec!["code", "code-insiders", "codium"],
            detect_paths: vec![p("{appdata}/Code/User"), p("{appdata}/Code - Insiders/User"), p("{appdata}/VSCodium/User")],
            scopes: vec![
                (
                    Scope::User,
                    Target {
                        fanout: true,
                        ..Target::new(
                            vec![
                                p("{appdata}/Code/User/mcp.json"),
                                p("{appdata}/Code - Insiders/User/mcp.json"),
                                p("{appdata}/VSCodium/User/mcp.json"),
                            ],
                            Format::Jsonc,
                            &["servers"],
                        )
                    },
                ),
                (Scope::Project, Target::new(vec![p("{project}/.vscode/mcp.json")], Format::Jsonc, &["servers"]).portable()),
            ],
            dialect: Dialect::VsCode,
            instructions: vec![],
            restart_hint: "Run “MCP: List Servers”, pick jack-ketch and choose Start (or reload the window).",
            manual_steps: "",
            installed_max_wait_ms: 50_000,
        },
        Harness {
            id: "zed",
            display_name: "Zed",
            tier: 1,
            docs_url: "https://zed.dev/docs/ai/mcp",
            binaries: vec!["zed", "zeditor"],
            detect_paths: vec![pw("{xdg_config}/zed", "{appdata}/Zed")],
            scopes: vec![
                (
                    Scope::User,
                    Target::new(
                        vec![pw("{xdg_config}/zed/settings.json", "{appdata}/Zed/settings.json")],
                        Format::Jsonc,
                        &["context_servers"],
                    ),
                ),
                (Scope::Project, Target::new(vec![p("{project}/.zed/settings.json")], Format::Jsonc, &["context_servers"]).portable()),
            ],
            dialect: Dialect::Zed,
            instructions: vec![pw("{xdg_config}/zed/AGENTS.md", "{appdata}/Zed/AGENTS.md")],
            restart_hint: "Zed reloads settings automatically; check Agent Panel → Settings → MCP Servers.",
            manual_steps: "",
            installed_max_wait_ms: 50_000,
        },
        Harness {
            id: "generic",
            display_name: "Other MCP client",
            tier: 2,
            docs_url: "https://modelcontextprotocol.io/docs/learn/client-concepts",
            binaries: vec![],
            detect_paths: vec![],
            scopes: vec![],
            dialect: Dialect::Plain,
            instructions: vec![],
            restart_hint: "",
            manual_steps: "Configure a stdio MCP server with the command and arguments below.",
            installed_max_wait_ms: 50_000,
        },
    ]
}

pub fn canonical_id(id: &str) -> String {
    let id = id.trim().to_lowercase();
    match id.as_str() {
        "claude" => "claude-code".into(),
        "desktop" | "claude-app" => "claude-desktop".into(),
        "vscode" | "code" => "vscode-copilot".into(),
        _ => id,
    }
}

pub fn lookup(id: &str) -> Option<Harness> {
    let id = canonical_id(id);
    harnesses().into_iter().find(|h| h.id == id)
}
