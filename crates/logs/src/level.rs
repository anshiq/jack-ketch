use serde::{Deserialize, Serialize};

use crate::Entry;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }

    pub fn from_alias(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "debug" | "trace" => Some(Self::Debug),
            "info" | "informational" | "notice" => Some(Self::Info),
            "warn" | "warning" => Some(Self::Warn),
            "err" | "error" | "fatal" | "critical" | "panic" => Some(Self::Error),
            _ => None,
        }
    }
}

pub fn parse_level(line: &str) -> Option<Level> {
    if let Some(level) = keyed(line, "level=", false) {
        return Some(level);
    }
    if let Some(level) = keyed(line, "\"level\"", true) {
        return Some(level);
    }
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(inner) = trimmed.strip_prefix('[')
        && let Some(close) = inner.find(']')
        && let Some(level) = Level::from_alias(&inner[..close])
    {
        return Some(level);
    }
    if let Some(colon) = trimmed.find(':')
        && colon > 0
        && let Some(level) = Level::from_alias(&trimmed[..colon])
    {
        return Some(level);
    }
    Level::from_alias(leading_token(trimmed))
}

pub fn filter_by_level(entries: Vec<Entry>, level: &str) -> Vec<Entry> {
    let requested = level.trim();
    if requested.is_empty() || requested.eq_ignore_ascii_case("all") {
        return entries;
    }
    let Some(wanted) = Level::from_alias(requested) else { return entries };
    entries.into_iter().filter(|entry| parse_level(&entry.line) == Some(wanted)).collect()
}

fn keyed(line: &str, key: &str, json: bool) -> Option<Level> {
    let start = line.find(key)? + key.len();
    let mut rest = &line[start..];
    if json {
        rest = rest.trim_start_matches([' ', '\t']).strip_prefix(':')?.trim_start_matches([' ', '\t']);
    }
    let value = if rest.starts_with('"') { quoted(rest)? } else { leading_token(rest) };
    Level::from_alias(value)
}

fn leading_token(text: &str) -> &str {
    let text = text.trim();
    let end = text.find([' ', '\t', ',', '}', ')', '"', ']']).unwrap_or(text.len());
    &text[..end]
}

fn quoted(text: &str) -> Option<&str> {
    let body = text.strip_prefix('"')?;
    let mut escaped = false;
    for (index, ch) in body.char_indices() {
        match ch {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '"' => return Some(&body[..index]),
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Stream;

    #[test]
    fn parses_known_formats() {
        let cases: [(&str, Option<Level>); 14] = [
            ("level=info", Some(Level::Info)),
            ("time=2024-01-01T00:00:00Z level=WARN msg=started", Some(Level::Warn)),
            (r#"{"ts":123,"level":"error","msg":"boom"}"#, Some(Level::Error)),
            (r#"{"level": "error", "msg": "x"}"#, Some(Level::Error)),
            ("[INFO] server listening", Some(Level::Info)),
            ("ERROR: failed to connect", Some(Level::Error)),
            ("warning: disk low", Some(Level::Warn)),
            ("debug message", Some(Level::Debug)),
            ("level=critical", Some(Level::Error)),
            ("level=fatal something went wrong", Some(Level::Error)),
            ("plain prose with no level", None),
            ("", None),
            ("https://example.com", None),
            ("msg=hello world", None),
        ];
        for (line, want) in cases {
            assert_eq!(parse_level(line), want, "{line:?}");
        }
    }

    #[test]
    fn quoted_value_honours_escapes() {
        assert_eq!(parse_level(r#"level="er\"ror""#), None);
        assert_eq!(parse_level(r#"level="warn""#), Some(Level::Warn));
    }

    #[test]
    fn filters_by_canonical_level() {
        let entry = |id, line: &str| Entry { id, timestamp: jiff::Timestamp::UNIX_EPOCH, stream: Stream::Stdout, line: line.into() };
        let entries = vec![
            entry(1, "level=info ok"),
            entry(2, r#"{"level":"error"} boom"#),
            entry(3, "WARN: careful"),
            entry(4, "[debug] trace"),
            entry(5, "no level"),
        ];
        let ids = |level: &str| filter_by_level(entries.clone(), level).iter().map(|e| e.id).collect::<Vec<_>>();
        assert_eq!(ids("error"), [2]);
        assert_eq!(ids("info"), [1]);
        assert_eq!(ids("WARN"), [3]);
        assert_eq!(ids("trace"), [4]);
        assert_eq!(ids("all"), [1, 2, 3, 4, 5]);
        assert_eq!(ids("bogus"), [1, 2, 3, 4, 5]);
    }
}
