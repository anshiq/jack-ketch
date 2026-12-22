use regex::Regex;

use crate::{Level, parse_level};

#[derive(Clone, Debug)]
pub enum Matcher {
    Pattern(Regex),
    Exact(String),
    Folded(String),
}

impl Matcher {
    pub fn compile(query: &str, regex: bool, case_sensitive: bool) -> Result<Self, String> {
        if regex {
            let pattern = if case_sensitive || query.starts_with("(?i)") { query.to_owned() } else { format!("(?i){query}") };
            return Regex::new(&pattern).map(Self::Pattern).map_err(|err| format!("invalid regex: {err}"));
        }
        Ok(if case_sensitive { Self::Exact(query.to_owned()) } else { Self::Folded(query.to_lowercase()) })
    }

    pub fn matches(&self, line: &str) -> bool {
        match self {
            Self::Pattern(pattern) => pattern.is_match(line),
            Self::Exact(needle) => line.contains(needle.as_str()),
            Self::Folded(needle) => line.to_lowercase().contains(needle.as_str()),
        }
    }
}

pub fn fts_query(query: &str) -> String {
    query.split_whitespace().map(|term| format!("\"{}\"", term.replace('"', "\"\""))).collect::<Vec<_>>().join(" ")
}

pub fn level_at_least(line: &str, minimum: &str) -> bool {
    let rank = |name: &str| match name.trim().to_ascii_lowercase().as_str() {
        "trace" => Some(0),
        "debug" => Some(1),
        "info" => Some(2),
        "warn" => Some(3),
        "error" => Some(4),
        "fatal" => Some(5),
        _ => None,
    };
    let actual = parse_level(line).unwrap_or(Level::Info);
    match (rank(actual.as_str()), rank(minimum)) {
        (Some(actual), Some(minimum)) => actual >= minimum,
        _ => true,
    }
}

pub fn parse_time_bound(value: &str) -> Option<i64> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if let Ok(number) = value.parse::<i64>() {
        return Some(if number < 1_000_000_000_000 { number * 1000 } else { number });
    }
    value.parse::<jiff::Timestamp>().ok().map(|timestamp| timestamp.as_millisecond())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_matching_honours_case_flag() {
        let folded = Matcher::compile("Error", false, false).expect("compiles");
        assert!(folded.matches("an ERROR happened"));
        let exact = Matcher::compile("Error", false, true).expect("compiles");
        assert!(!exact.matches("an ERROR happened"));
        assert!(exact.matches("an Error happened"));
    }

    #[test]
    fn regex_matching_is_case_insensitive_by_default() {
        let pattern = Matcher::compile(r"port \d+", true, false).expect("compiles");
        assert!(pattern.matches("Listening on PORT 3000"));
        assert!(Matcher::compile("(", true, false).is_err_and(|err| err.starts_with("invalid regex")));
        let strict = Matcher::compile("PORT", true, true).expect("compiles");
        assert!(!strict.matches("port"));
    }

    #[test]
    fn fts_query_quotes_every_term() {
        assert_eq!(fts_query(r#"conn "refused" now"#), r#""conn" """refused""" "now""#);
        assert_eq!(fts_query("  "), "");
    }

    #[test]
    fn level_threshold() {
        assert!(level_at_least("ERROR: boom", "warn"));
        assert!(!level_at_least("debug: noise", "info"));
        assert!(level_at_least("no level here", "info"));
        assert!(!level_at_least("no level here", "warn"));
        assert!(level_at_least("anything", "bogus"));
        assert!(!level_at_least("level=error x", "fatal"));
    }

    #[test]
    fn time_bounds_accept_seconds_millis_and_rfc3339() {
        assert_eq!(parse_time_bound("1700000000"), Some(1_700_000_000_000));
        assert_eq!(parse_time_bound("1700000000123"), Some(1_700_000_000_123));
        assert_eq!(parse_time_bound("2024-01-01T00:00:00Z"), Some(1_704_067_200_000));
        assert_eq!(parse_time_bound("yesterday"), None);
        assert_eq!(parse_time_bound(""), None);
    }
}
