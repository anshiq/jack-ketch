use std::collections::BTreeMap;

use base64::Engine;
use serde_json::Value;

use crate::harness::{Dialect, Harness, SERVER_NAME};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerSpec {
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    Object(Vec<(String, Node)>),
    Array(Vec<Node>),
    Leaf(Value),
}

impl Node {
    pub fn object(pairs: Vec<(&str, Node)>) -> Self {
        Self::Object(pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
    }

    pub fn text(value: &str) -> Self {
        Self::Leaf(Value::String(value.to_owned()))
    }

    pub fn strings(values: &[String]) -> Self {
        Self::Array(values.iter().map(|v| Self::text(v)).collect())
    }

    pub fn to_value(&self) -> Value {
        match self {
            Self::Object(pairs) => Value::Object(pairs.iter().map(|(k, v)| (k.clone(), v.to_value())).collect()),
            Self::Array(items) => Value::Array(items.iter().map(Self::to_value).collect()),
            Self::Leaf(value) => value.clone(),
        }
    }

    pub fn compact(&self) -> String {
        match self {
            Self::Object(pairs) => format!(
                "{{{}}}",
                pairs.iter().map(|(k, v)| format!("{}:{}", Value::String(k.clone()), v.compact())).collect::<Vec<_>>().join(",")
            ),
            Self::Array(items) => format!("[{}]", items.iter().map(Self::compact).collect::<Vec<_>>().join(",")),
            Self::Leaf(value) => value.to_string(),
        }
    }

    pub fn pretty(&self, prefix: &str, unit: &str) -> String {
        match self {
            Self::Object(pairs) if pairs.is_empty() => "{}".into(),
            Self::Array(items) if items.is_empty() => "[]".into(),
            Self::Object(pairs) => {
                let inner = format!("{prefix}{unit}");
                let body: Vec<String> =
                    pairs.iter().map(|(k, v)| format!("{inner}{}: {}", Value::String(k.clone()), v.pretty(&inner, unit))).collect();
                format!("{{\n{}\n{prefix}}}", body.join(",\n"))
            }
            Self::Array(items) => {
                let inner = format!("{prefix}{unit}");
                let body: Vec<String> = items.iter().map(|v| format!("{inner}{}", v.pretty(&inner, unit))).collect();
                format!("[\n{}\n{prefix}]", body.join(",\n"))
            }
            Self::Leaf(value) => value.to_string(),
        }
    }
}

fn env_node(env: &BTreeMap<String, String>) -> Node {
    Node::Object(env.iter().map(|(k, v)| (k.clone(), Node::text(v))).collect())
}

pub fn entry(dialect: Dialect, spec: &ServerSpec) -> Node {
    let command = ("command", Node::text(&spec.command));
    let args = ("args", Node::strings(&spec.args));
    let mut pairs = match dialect {
        Dialect::Claude | Dialect::TypedStdio | Dialect::VsCode => vec![("type", Node::text("stdio")), command, args],
        Dialect::Zed => vec![("source", Node::text("custom")), command, args, ("env", env_node(&spec.env))],
        _ => vec![command, args],
    };
    if !spec.env.is_empty() && dialect != Dialect::Zed {
        pairs.push(("env", env_node(&spec.env)));
    }
    if matches!(dialect, Dialect::Claude | Dialect::Gemini) {
        pairs.push(("timeout", Node::Leaf(Value::from(660_000))));
    }
    Node::object(pairs)
}

pub fn shell_quote(text: &str) -> String {
    let safe = !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:=@+,".contains(c));
    if safe { text.to_owned() } else { format!("'{}'", text.replace('\'', r"'\''")) }
}

pub fn shell_join(args: &[String]) -> String {
    args.iter().map(|a| shell_quote(a)).collect::<Vec<_>>().join(" ")
}

fn command_line(spec: &ServerSpec) -> Vec<String> {
    let mut out = vec![spec.command.clone()];
    out.extend(spec.args.iter().cloned());
    out
}

pub fn cli_add(harness: &Harness, spec: &ServerSpec) -> Option<String> {
    Some(match harness.id {
        "claude-code" => format!("claude mcp add-json --scope user jack-ketch {}", shell_quote(&entry(Dialect::Claude, spec).compact())),
        "codex" => format!("codex mcp add jack-ketch -- {}", shell_join(&command_line(spec))),
        "gemini" => format!("gemini mcp add -s user --timeout 660000 jack-ketch {}", shell_join(&command_line(spec))),
        "vscode-copilot" => {
            let node = Node::object(vec![
                ("name", Node::text(SERVER_NAME)),
                ("type", Node::text("stdio")),
                ("command", Node::text(&spec.command)),
                ("args", Node::strings(&spec.args)),
            ]);
            format!("code --add-mcp {}", shell_quote(&node.compact()))
        }
        _ => return None,
    })
}

pub fn deeplink(harness: &Harness, spec: &ServerSpec) -> Option<String> {
    if harness.id != "cursor" {
        return None;
    }
    let config = entry(Dialect::TypedStdio, spec).compact();
    let encoded = base64::engine::general_purpose::STANDARD.encode(config);
    let escaped = percent_encoding::utf8_percent_encode(&encoded, percent_encoding::NON_ALPHANUMERIC).to_string();
    Some(format!("cursor://anysphere.cursor-deeplink/mcp/install?name=jack-ketch&config={escaped}"))
}
