use std::sync::LazyLock;

use regex::Regex;

use crate::Entry;

const KEEP_LEADING_FRAMES: usize = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Compacted {
    pub entry: Entry,
    pub count: usize,
    pub last_id: u64,
    pub folded: usize,
}

struct Patterns {
    ansi: Regex,
    timestamp: Regex,
    uuid: Regex,
    hex: Regex,
    number: Regex,
    frames: Vec<Regex>,
}

const DEPENDENCY_MARKERS: [&str; 22] = [
    "node_modules",
    "site-packages",
    "dist-packages",
    "/usr/lib/",
    "/usr/local/lib/",
    "/go/pkg/mod/",
    "/pkg/mod/",
    "/usr/local/go/src/",
    "/share/go/src/",
    "/go/src/runtime/",
    "node:internal",
    "<frozen ",
    "/rustc/",
    "/.cargo/registry/",
    "java.base/",
    "jdk.internal",
    "sun.reflect",
    "org.springframework",
    "Microsoft.AspNetCore",
    "System.Private.CoreLib",
    "/lib/python",
    "webpack/bootstrap",
];

fn compile(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|err| panic!("built-in pattern {pattern:?} is invalid: {err}"))
}

static PATTERNS: LazyLock<Patterns> = LazyLock::new(|| Patterns {
    ansi: compile(r"\x1b\[[0-9;?]*[ -/]*[@-~]"),
    timestamp: compile(r"^\s*(\[?\d{4}-\d{2}-\d{2}[T ][\d:.,]+(Z|[+-]\d{2}:?\d{2})?\]?|\[?\d{2}:\d{2}:\d{2}(\.\d+)?\]?)\s*"),
    uuid: compile(r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b"),
    hex: compile(r"\b0x[0-9a-fA-F]+\b|\b[0-9a-f]{12,}\b"),
    number: compile(r"\d+(\.\d+)?"),
    frames: [
        r"^\s+at\s",
        r#"^\s+File "[^"]+", line \d+"#,
        r"^\s+\.\.\. \d+ (more|common frames omitted)",
        r"^\s*\S+\.go:\d+( \+0x[0-9a-f]+)?$",
        r"^(created by )?[\w./*-]+\.[\w*()\[\]]+\(.*\)$",
        r"^\s+\d+: [\w:<>]+",
        r"^\s+at [\w$.<>]+\(",
    ]
    .into_iter()
    .map(compile)
    .collect(),
});

pub fn normalize(line: &str) -> String {
    let p = &*PATTERNS;
    let text = p.ansi.replace_all(line, "");
    let text = p.timestamp.replace_all(&text, "");
    let text = p.uuid.replace_all(&text, "<uuid>");
    let text = p.hex.replace_all(&text, "<hex>");
    let text = p.number.replace_all(&text, "#");
    text.trim().to_owned()
}

pub fn is_stack_frame(line: &str) -> bool {
    !line.trim().is_empty() && PATTERNS.frames.iter().any(|frame| frame.is_match(line))
}

pub fn is_dependency_frame(line: &str) -> bool {
    DEPENDENCY_MARKERS.iter().any(|marker| line.contains(marker))
}

pub fn compact(entries: &[Entry]) -> Vec<Compacted> {
    let mut out: Vec<Compacted> = Vec::with_capacity(entries.len());
    let mut frames_in_run = 0;
    let mut index = 0;
    while index < entries.len() {
        let entry = &entries[index];
        if is_stack_frame(&entry.line) {
            frames_in_run += 1;
            if frames_in_run > KEEP_LEADING_FRAMES && is_dependency_frame(&entry.line) {
                let run = entries[index..].iter().take_while(|e| is_stack_frame(&e.line) && is_dependency_frame(&e.line)).count();
                if run > 1 {
                    let last = &entries[index + run - 1];
                    let line = format!("    … {} folded", plural(run, "dependency frame"));
                    out.push(Compacted { entry: Entry { line, ..entry.clone() }, count: 1, last_id: last.id, folded: run });
                    index += run;
                    continue;
                }
            }
        } else {
            frames_in_run = 0;
        }
        if let Some(previous) = out.last_mut()
            && previous.folded == 0
            && previous.entry.stream == entry.stream
            && same_shape(&previous.entry.line, &entry.line)
        {
            previous.count += 1;
            previous.last_id = entry.id;
        } else {
            out.push(Compacted { entry: entry.clone(), count: 1, last_id: entry.id, folded: 0 });
        }
        index += 1;
    }
    out
}

fn same_shape(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    if is_stack_frame(a) || is_stack_frame(b) {
        return false;
    }
    let normalized = normalize(a);
    !normalized.is_empty() && normalized == normalize(b)
}

fn plural(count: usize, word: &str) -> String {
    if count == 1 { format!("{count} {word}") } else { format!("{count} {word}s") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Stream;

    fn entries(lines: &[&str]) -> Vec<Entry> {
        lines
            .iter()
            .enumerate()
            .map(|(id, line)| Entry { id: id as u64, timestamp: jiff::Timestamp::UNIX_EPOCH, stream: Stream::Stderr, line: (*line).into() })
            .collect()
    }

    #[test]
    fn normalize_strips_volatile_parts() {
        assert_eq!(
            normalize("2024-05-01T10:00:00Z \x1b[31mGET /users/42 took 12.5ms id=0xdeadbeef 123e4567-e89b-12d3-a456-426614174000\x1b[0m"),
            "GET /users/# took #ms id=<hex> <uuid>"
        );
    }

    #[test]
    fn repeated_shapes_collapse() {
        let out = compact(&entries(&["retry 1 of 5", "retry 2 of 5", "retry 3 of 5", "done"]));
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].count, 3);
        assert_eq!(out[0].last_id, 2);
        assert_eq!(out[1].entry.line, "done");
    }

    #[test]
    fn dependency_frames_fold_after_leading_frames() {
        let out = compact(&entries(&[
            "TypeError: boom",
            "    at handler (/app/src/api.js:10:5)",
            "    at route (/app/src/router.js:4:2)",
            "    at main (/app/src/index.js:1:1)",
            "    at Layer.handle (/app/node_modules/express/lib/layer.js:95:5)",
            "    at next (/app/node_modules/express/lib/route.js:137:13)",
            "    at Route.dispatch (/app/node_modules/express/lib/route.js:112:3)",
        ]));
        assert_eq!(out.len(), 5);
        assert_eq!(out[4].folded, 3);
        assert_eq!(out[4].entry.line, "    … 3 dependency frames folded");
        assert_eq!(out[4].last_id, 6);
    }

    #[test]
    fn stack_frames_are_detected() {
        assert!(is_stack_frame("    at foo (bar.js:1:2)"));
        assert!(is_stack_frame(r#"  File "/x.py", line 3, in f"#));
        assert!(is_stack_frame("\t/home/u/main.go:42 +0x1d"));
        assert!(!is_stack_frame("plain message"));
        assert!(!is_stack_frame("   "));
    }

    #[test]
    fn frames_never_merge_by_shape() {
        let out = compact(&entries(&["    at a (x.js:1:1)", "    at a (x.js:2:1)"]));
        assert_eq!(out.len(), 2);
    }
}
