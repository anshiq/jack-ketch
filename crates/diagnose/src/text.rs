use std::path::{Component, Path, PathBuf};

use regex::Regex;

macro_rules! re {
    ($pattern:expr) => {{
        static PATTERN: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new($pattern).expect("valid pattern"));
        &*PATTERN
    }};
}

pub(crate) use re;

pub fn strip_ansi(text: &str) -> String {
    re!(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07]*\x07").replace_all(text, "").into_owned()
}

pub(crate) fn groups(pattern: &Regex, text: &str) -> Option<Vec<String>> {
    pattern.captures(text).map(|caps| caps.iter().map(|group| group.map_or_else(String::new, |m| m.as_str().to_owned())).collect())
}

pub(crate) fn truncate(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

pub(crate) fn number<T: std::str::FromStr + Default>(text: &str) -> T {
    text.parse().unwrap_or_default()
}

pub(crate) fn clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() && !out.has_root() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() { PathBuf::from(".") } else { out }
}

pub(crate) fn within(base: &Path, target: &Path) -> Option<String> {
    let base = clean(base);
    let target = clean(target);
    let rest = target.strip_prefix(&base).ok()?;
    let rel = rest.to_string_lossy().replace('\\', "/");
    Some(if rel.is_empty() { ".".to_owned() } else { rel })
}

pub(crate) fn rel_or_self(base: &str, path: &str) -> String {
    if path.is_empty() {
        return ".".to_owned();
    }
    within(Path::new(base), Path::new(path)).unwrap_or_else(|| path.to_owned())
}

pub(crate) fn base_name(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return if path.is_empty() { ".".to_owned() } else { "/".to_owned() };
    }
    trimmed.rsplit('/').next().unwrap_or(trimmed).to_owned()
}

pub(crate) fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[index + 1..index + 3])
            && let Ok(value) = u8::from_str_radix(hex, 16)
        {
            out.push(value);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ansi_sequences_are_removed() {
        assert_eq!(strip_ansi("\x1b[31merror\x1b[0m: x \x1b]0;title\x07"), "error: x ");
    }

    #[test]
    fn truncation_respects_char_boundaries() {
        assert_eq!(truncate("héllo", 2), "h…");
        assert_eq!(truncate("abc", 3), "abc");
    }

    #[test]
    fn relative_paths_only_within_base() {
        assert_eq!(within(Path::new("/a/b"), Path::new("/a/b/c/../d")), Some("d".to_owned()));
        assert_eq!(within(Path::new("/a/b"), Path::new("/a/b")), Some(".".to_owned()));
        assert_eq!(within(Path::new("/a/b"), Path::new("/a/bc")), None);
        assert_eq!(base_name("/x/y.env"), "y.env");
        assert_eq!(percent_decode("p%40ss%2"), "p@ss%2");
    }
}
