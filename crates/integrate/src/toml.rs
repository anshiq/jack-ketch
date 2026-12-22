use std::sync::LazyLock;

use regex::Regex;

use crate::entry::ServerSpec;

fn re(pattern: &str) -> Regex {
    match Regex::new(pattern) {
        Ok(re) => re,
        Err(err) => panic!("bad pattern {pattern}: {err}"),
    }
}

static OUR_HEADER: LazyLock<Regex> =
    LazyLock::new(|| re(r#"^\s*\[\s*mcp_servers\s*\.\s*(?:"jack-ketch"|'jack-ketch'|jack-ketch)\s*(?:\.[^\]]*)?\]\s*(?:#.*)?$"#));
static ANY_HEADER: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*\["));
static SERVERS_HEADER: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*\[\s*mcp_servers\s*\]\s*(?:#.*)?$"));
static INLINE_IN_TABLE: LazyLock<Regex> = LazyLock::new(|| re(r#"^\s*(?:"jack-ketch"|'jack-ketch'|jack-ketch)\s*="#));
static DOTTED_AT_ROOT: LazyLock<Regex> = LazyLock::new(|| re(r#"^\s*mcp_servers\s*\.\s*(?:"jack-ketch"|'jack-ketch'|jack-ketch)\s*[.=]"#));
static COMMAND_LINE: LazyLock<Regex> = LazyLock::new(|| re(r#"^\s*command\s*=\s*"((?:[^"\\]|\\.)*)""#));
static ARGS_LINE: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*args\s*=\s*\[(.*)\]"));
static QUOTED: LazyLock<Regex> = LazyLock::new(|| re(r#""((?:[^"\\]|\\.)*)""#));
static BARE_KEY: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Za-z0-9_-]+$"));

const UNMANAGED: &str = "jack-ketch is configured with an inline or dotted TOML form; remove it by hand and retry";

fn collapse_blanks(lines: Vec<&str>) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::with_capacity(lines.len());
    for line in lines {
        if line.trim().is_empty() && out.last().is_some_and(|l| l.trim().is_empty()) {
            continue;
        }
        out.push(line);
    }
    out
}

pub fn strip(src: &str) -> Result<(String, Vec<String>), String> {
    let mut out: Vec<&str> = Vec::new();
    let mut ours: Vec<&str> = Vec::new();
    let (mut in_ours, mut in_servers, mut seen_header) = (false, false, false);
    for line in src.split('\n') {
        if OUR_HEADER.is_match(line) {
            (in_ours, in_servers, seen_header) = (true, false, true);
            ours.push(line);
            continue;
        }
        if ANY_HEADER.is_match(line) {
            if in_ours {
                let mut keep = ours.len();
                while keep > 1 {
                    let t = ours[keep - 1].trim();
                    if !t.is_empty() && !t.starts_with('#') {
                        break;
                    }
                    keep -= 1;
                }
                out.extend(ours.drain(keep..));
            }
            in_ours = false;
            in_servers = SERVERS_HEADER.is_match(line);
            seen_header = true;
            out.push(line);
            continue;
        }
        if in_ours {
            ours.push(line);
            continue;
        }
        if (!seen_header && DOTTED_AT_ROOT.is_match(line)) || (in_servers && INLINE_IN_TABLE.is_match(line)) {
            return Err(UNMANAGED.into());
        }
        out.push(line);
    }
    Ok((collapse_blanks(out).join("\n"), ours.into_iter().map(str::to_owned).collect()))
}

pub fn upsert(src: &str, block: &str) -> Result<String, String> {
    let (stripped, _) = strip(src)?;
    let body = stripped.trim_end_matches('\n');
    if body.trim().is_empty() { Ok(block.to_owned()) } else { Ok(format!("{body}\n\n{block}")) }
}

pub fn remove(src: &str) -> Result<String, String> {
    let (stripped, ours) = strip(src)?;
    if ours.is_empty() {
        return Ok(src.to_owned());
    }
    let body = stripped.trim_end_matches('\n');
    if body.trim().is_empty() { Ok(String::new()) } else { Ok(format!("{body}\n")) }
}

pub fn quote(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn key(text: &str) -> String {
    if BARE_KEY.is_match(text) { text.to_owned() } else { quote(text) }
}

pub fn codex_block(spec: &ServerSpec) -> String {
    let args: Vec<String> = spec.args.iter().map(|a| quote(a)).collect();
    let mut out = format!(
        "[mcp_servers.jack-ketch]\ncommand = {}\nargs = [{}]\nstartup_timeout_sec = 30\ntool_timeout_sec = 660\n",
        quote(&spec.command),
        args.join(", ")
    );
    if !spec.env.is_empty() {
        out.push_str("\n[mcp_servers.jack-ketch.env]\n");
        for (k, v) in &spec.env {
            out.push_str(&format!("{} = {}\n", key(k), quote(v)));
        }
    }
    out
}

fn unquote(text: &str) -> Option<String> {
    serde_json::from_str(&format!("\"{text}\"")).ok()
}

pub fn entry(ours: &[String]) -> (String, Vec<String>) {
    let mut command = String::new();
    let mut args: Option<Vec<String>> = None;
    for line in ours {
        if command.is_empty()
            && let Some(m) = COMMAND_LINE.captures(line)
        {
            command = unquote(&m[1]).unwrap_or_default();
        }
        if args.is_none()
            && let Some(m) = ARGS_LINE.captures(line)
        {
            args = Some(QUOTED.captures_iter(&m[1]).filter_map(|q| unquote(&q[1])).collect());
        }
    }
    (command, args.unwrap_or_default())
}
