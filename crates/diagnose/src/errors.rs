use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use jk_logs::{is_dependency_frame, is_stack_frame, normalize, parse_level};
use jk_proto::api::{ErrorGroup, ErrorLocation};
use regex::Regex;
use sha1::{Digest, Sha1};

use crate::text::{clean, groups, number, re, strip_ansi, within};

pub const KIND_COMPILE: &str = "compile_error";
pub const KIND_EXCEPTION: &str = "exception";
pub const KIND_PANIC: &str = "panic";
pub const KIND_TEST: &str = "test_failure";
pub const KIND_LINT: &str = "lint_error";
pub const KIND_LOG: &str = "log_error";
pub const KIND_BROWSER: &str = "browser_error";

const MAX_SAMPLE: usize = 8;
const MAX_FRAMES: usize = 60;
const MAX_LOCATIONS: usize = 5;
const MAX_MESSAGE: usize = 400;

macro_rules! src_ext {
    () => {
        r"(?:go|tsx?|jsx?|mjs|cjs|mts|cts|html?|py|pyi|rs|java|kt|kts|scala|cs|fs|vb|rb|php|swift|c|cc|cpp|cxx|h|hh|hpp|m|mm|vue|svelte|astro|ex|exs|erl|dart|lua|zig|sol|proto|sql|graphql|prisma|razor|cshtml)"
    };
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ErrLine {
    pub id: u64,
    pub time: Option<Timestamp>,
    pub stream: String,
    pub text: String,
}

#[derive(Clone, Debug, Default)]
pub struct ErrorScan {
    pub lines: Vec<ErrLine>,
    pub root: PathBuf,
    pub workdir: PathBuf,
    pub baseline: Option<HashSet<String>>,
    pub limit: usize,
}

pub(crate) fn pytest_fail() -> &'static Regex {
    re!(r"^FAILED (\S+?)::(\S+)(?: - (.+))?$")
}

fn reject_log_error() -> &'static Regex {
    re!(r"(?i)(?:^|[\s\[|])(?:error|fatal|crit(?:ical)?|severe)(?:[\]|:]|\s|$)")
}

fn loc_paren() -> &'static Regex {
    re!(concat!(r"\(?(?:file://)?((?:[A-Za-z]:)?(?:webpack:///)?[\w./\\@~+-]*[\w-]\.", src_ext!(), r"):(\d+)(?::(\d+))?\)?"))
}

fn py_frame() -> &'static Regex {
    re!(r#"^\s+File "([^"]+)", line (\d+)"#)
}

fn jest_fail() -> &'static Regex {
    re!(r"^\s*● (.+?)(?: › (.+))?$")
}

struct Block {
    kind: &'static str,
    message: String,
    first: ErrLine,
    lines: Vec<String>,
    locations: Vec<ErrorLocation>,
}

struct Scanner<'a> {
    scan: &'a ErrorScan,
    lines: Vec<ErrLine>,
    blocks: Vec<Block>,
    exists: RefCell<HashMap<PathBuf, bool>>,
}

pub fn extract_errors(scan: &ErrorScan) -> Vec<ErrorGroup> {
    let lines =
        scan.lines.iter().map(|line| ErrLine { text: strip_ansi(&line.text).trim_end_matches('\r').to_owned(), ..line.clone() }).collect();
    let mut scanner = Scanner { scan, lines, blocks: Vec::new(), exists: RefCell::new(HashMap::new()) };
    let mut index = 0;
    while index < scanner.lines.len() {
        let next = scanner.matches(index);
        index = if next <= index { index + 1 } else { next };
    }
    scanner.group()
}

pub fn fingerprints(scan: &ErrorScan) -> HashSet<String> {
    extract_errors(scan).into_iter().map(|group| group.fingerprint).collect()
}

fn benign(text: &str) -> bool {
    let lower = text.to_lowercase();
    [
        "0 errors",
        "no errors",
        "errors: 0",
        "error_count=0",
        "without errors",
        "errorhandler",
        "error.html",
        "errors.go",
        "onerror",
        "error boundary",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn join_message(name: &str, message: &str) -> String {
    let message = message.trim();
    if message.is_empty() { name.to_owned() } else { format!("{name}: {message}") }
}

impl Scanner<'_> {
    fn text(&self, index: usize) -> &str {
        &self.lines[index].text
    }

    fn add(&mut self, kind: &'static str, message: &str, first: ErrLine, mut lines: Vec<String>, locations: Vec<ErrorLocation>) {
        let mut message = message.trim().to_owned();
        if message.is_empty() {
            message = first.text.trim().to_owned();
        }
        if message.len() > MAX_MESSAGE {
            let mut end = MAX_MESSAGE;
            while !message.is_char_boundary(end) {
                end -= 1;
            }
            message = format!("{}…", &message[..end]);
        }
        lines.truncate(MAX_SAMPLE);
        self.blocks.push(Block { kind, message, first, lines, locations });
    }

    fn matches(&mut self, i: usize) -> usize {
        let line = self.lines[i].clone();
        let t = line.text.as_str();
        if t.trim().is_empty() {
            return i + 1;
        }
        if let Some(m) = groups(re!(r"^\[browser\] error: (.+?)(?: \(at [^)]+\))?(?: page=\S+)?$"), t) {
            return self.trace(i, KIND_BROWSER, m[1].clone());
        }
        let tsc = re!(r"^((?:[A-Za-z]:)?[\w./\\@+-]+\.(?:tsx?|jsx?|mts|cts|vue|svelte))\((\d+),(\d+)\): (?:error|warning) (TS\d+): (.+)$");
        if let Some(m) = groups(tsc, t) {
            let loc = self.loc(&m[1], &m[2], &m[3]);
            self.add(KIND_COMPILE, &format!("{}: {}", m[4], m[5]), line.clone(), vec![t.to_owned()], vec![loc]);
            return i + 1;
        }
        let csharp = re!(r"^((?:[A-Za-z]:)?[^\s(]+\.(?:cs|fs|vb|razor|cshtml))\((\d+),(\d+)\): error (\w+\d+): (.+?)(?: \[.+\])?$");
        if let Some(m) = groups(csharp, t) {
            let loc = self.loc(&m[1], &m[2], &m[3]);
            self.add(KIND_COMPILE, &format!("{}: {}", m[4], m[5]), line.clone(), vec![t.to_owned()], vec![loc]);
            return i + 1;
        }
        let go_compile = re!(r"^(?:#\s+\S+\s*)?((?:\.{0,2}/)?[\w./@+-]+\.go):(\d+):(\d+): (.+)$");
        if let Some(m) = groups(go_compile, t)
            && !t.contains("_test.go:")
        {
            let loc = self.loc(&m[1], &m[2], &m[3]);
            self.add(KIND_COMPILE, &m[4], line.clone(), vec![t.to_owned()], vec![loc]);
            return i + 1;
        }
        let colon_loc = re!(concat!(
            r"^((?:[A-Za-z]:)?[\w./\\@~+-]+\.",
            src_ext!(),
            r"):(\d+):(\d+):?\s+(?:(?:fatal )?error|Error|ERROR)(?:\[[\w-]+\])?:?\s*(.+)$"
        ));
        if let Some(m) = groups(colon_loc, t) {
            let loc = self.loc(&m[1], &m[2], &m[3]);
            self.add(KIND_COMPILE, &m[4], line.clone(), vec![t.to_owned()], vec![loc]);
            return i + 1;
        }
        let rust_head = re!(r"^error(?:\[(E\d+)\])?: (.+)$");
        let rust_loc = re!(r"^\s*--> ((?:[A-Za-z]:)?[\w./\\@+-]+):(\d+):(\d+)");
        if let Some(m) = groups(rust_head, t)
            && !m[2].starts_with("could not compile")
            && !m[2].starts_with("aborting due to")
        {
            let (end, mut locations, sample) =
                self.follow(i + 1, 6, |s| rust_loc.is_match(s) || s.trim().starts_with('|') || s.trim().is_empty());
            for j in i + 1..end {
                if let Some(lm) = groups(rust_loc, self.text(j)) {
                    locations.insert(0, self.loc(&lm[1], &lm[2], &lm[3]));
                    break;
                }
            }
            let message = if m[1].is_empty() { m[2].clone() } else { format!("{}: {}", m[1], m[2]) };
            let mut lines = vec![t.to_owned()];
            lines.extend(sample);
            self.add(KIND_COMPILE, &message, line.clone(), lines, locations);
            return end;
        }
        let eslint_file = re!(concat!(r"^((?:[A-Za-z]:)?[/\\.~]?[\w./\\@+-]+\.", src_ext!(), r")$"));
        let eslint_row = re!(r"^\s+(\d+):(\d+)\s+error\s+(.+?)(?:\s{2,}([\w/@.-]+))?$");
        if let Some(m) = groups(eslint_file, t)
            && i + 1 < self.lines.len()
            && eslint_row.is_match(self.text(i + 1))
        {
            let mut j = i + 1;
            while j < self.lines.len() {
                let Some(row) = groups(eslint_row, self.text(j)) else { break };
                let message = if row[4].is_empty() { row[3].clone() } else { format!("{} ({})", row[3], row[4]) };
                let loc = self.loc(&m[1], &row[1], &row[2]);
                let row_line = self.lines[j].clone();
                let sample = vec![m[1].clone(), row_line.text.clone()];
                self.add(KIND_LINT, &message, row_line, sample, vec![loc]);
                j += 1;
            }
            return j;
        }
        if re!(r"^\s*Traceback \(most recent call last\):").is_match(t) {
            return self.python(i);
        }
        if let Some(m) = groups(re!(r"^panic: (.+)$"), t) {
            return self.trace(i, KIND_PANIC, m[1].clone());
        }
        if let Some(m) = groups(re!(r"^fatal error: (.+)$"), t) {
            return self.trace(i, KIND_PANIC, m[1].clone());
        }
        if let Some(m) = groups(pytest_fail(), t) {
            let message = if m[3].is_empty() { m[2].clone() } else { format!("{}: {}", m[2], m[3]) };
            let loc = self.loc(&m[1], "", "");
            self.add(KIND_TEST, &message, line.clone(), vec![t.to_owned()], vec![loc]);
            return i + 1;
        }
        if let Some(m) = groups(re!(r"^((?:[\w./-]+/)?[\w-]+\.py):(\d+): (\w+(?:Error|Exception)?)$"), t) {
            let loc = self.loc(&m[1], &m[2], "");
            self.add(KIND_TEST, &m[3], line.clone(), vec![t.to_owned()], vec![loc]);
            return i + 1;
        }
        if let Some(m) = groups(re!(r"^\s*--- FAIL: (\S+)"), t) {
            let go_test_loc = re!(r"^\s+([\w./-]+_test\.go):(\d+): (.+)$");
            let mut locations = Vec::new();
            let mut sample = vec![t.to_owned()];
            let mut message = m[1].clone();
            let mut j = i + 1;
            while j < self.lines.len() && j < i + 12 {
                let Some(lm) = groups(go_test_loc, self.text(j)) else { break };
                if locations.is_empty() {
                    message = format!("{}: {}", m[1], lm[3].trim());
                }
                locations.push(self.loc(&lm[1], &lm[2], ""));
                sample.push(self.text(j).to_owned());
                j += 1;
            }
            self.add(KIND_TEST, &message, line.clone(), sample, locations);
            return j;
        }
        if jest_fail().is_match(t) && t.trim().starts_with('●') && !t.contains("Console") {
            let (end, locations, sample) = self.follow(i + 1, 40, |s| !jest_fail().is_match(s) || !s.trim().starts_with('●'));
            let mut message = t.trim().trim_start_matches('●').trim().to_owned();
            for s in &sample {
                let st = s.trim();
                if !st.is_empty()
                    && !is_stack_frame(s)
                    && !st.starts_with('>')
                    && !st.starts_with('|')
                    && !st.as_bytes().first().is_some_and(u8::is_ascii_digit)
                {
                    message = format!("{message}: {st}");
                    break;
                }
            }
            let mut lines = vec![t.to_owned()];
            lines.extend(sample);
            self.add(KIND_TEST, &message, line.clone(), lines, locations);
            return end;
        }
        if let Some(m) = groups(re!(r"^\s*(?:FAIL|×|✗)\s+(\S+\.(?:test|spec)\.[jt]sx?)(?:\s+>\s+(.+))?"), t) {
            let message = if m[2].is_empty() { m[1].clone() } else { format!("{} > {}", m[1], m[2]) };
            let loc = self.loc(&m[1], "", "");
            self.add(KIND_TEST, &message, line.clone(), vec![t.to_owned()], vec![loc]);
            return i + 1;
        }
        if let Some(m) = groups(
            re!(r#"^(?:Exception in thread "[^"]*" |Caused by: )?((?:[a-z_$][\w$]*\.)+[A-Z][\w$]*(?:Exception|Error))(?::\s*(.*))?$"#),
            t,
        ) {
            return self.trace(i, KIND_EXCEPTION, join_message(&m[1], &m[2]));
        }
        if let Some(m) =
            groups(re!(r"^\s*(?:Unhandled exception\. )?(System\.[\w.]+Exception|[\w]+\.[\w.]*[A-Z]\w*Exception)(?::\s*(.*))?$"), t)
        {
            return self.trace(i, KIND_EXCEPTION, join_message(&m[1], &m[2]));
        }
        let js_exception = re!(
            r"^\s*(?:Uncaught |Unhandled(?:PromiseRejection)?(?:Warning)?:?\s*|\[?ERROR\]?\s*)?([A-Z]\w*(?:Error|Exception))(?:\s*\[[\w-]+\])?(?::\s+(.*)|$)"
        );
        if let Some(m) = groups(js_exception, t)
            && (!m[2].is_empty() || i + 1 < self.lines.len() && is_stack_frame(self.text(i + 1)))
        {
            return self.trace(i, KIND_EXCEPTION, join_message(&m[1], &m[2]));
        }
        let vite = re!(
            r"(?i)^(?:\[[\w:-]+\]\s*)?(?:✘ \[ERROR\]|\[vite\][^:]*error|error during build|failed to compile|Module not found|ERROR in)\s*:?\s*(.*)$"
        );
        if let Some(m) = groups(vite, t) {
            let (end, locations, sample) = self.follow(i + 1, 12, |s| !s.trim().is_empty());
            let mut message = m[1].clone();
            if message.is_empty()
                && let Some(first) = sample.first()
            {
                message = first.trim().to_owned();
            }
            let mut lines = vec![t.to_owned()];
            lines.extend(sample);
            self.add(KIND_COMPILE, &message, line.clone(), lines, locations);
            return end;
        }
        if is_stack_frame(t) {
            return i + 1;
        }
        let level = parse_level(t).map(|level| level.as_str());
        if level == Some("error") || level.is_none() && reject_log_error().is_match(t) && !benign(t) {
            let mut locations = Vec::new();
            if let Some(loc) = self.line_loc(t) {
                locations.push(loc);
            }
            let (end, frame_locations, sample) = self.follow(i + 1, MAX_FRAMES, is_stack_frame);
            locations.extend(frame_locations);
            let mut lines = vec![t.to_owned()];
            lines.extend(sample);
            self.add(KIND_LOG, t, line.clone(), lines, locations);
            return end;
        }
        i + 1
    }

    fn follow(&self, from: usize, max: usize, keep: impl Fn(&str) -> bool) -> (usize, Vec<ErrorLocation>, Vec<String>) {
        let mut locations = Vec::new();
        let mut sample = Vec::new();
        let mut j = from;
        while j < self.lines.len() && j < from + max {
            let s = self.text(j);
            if !keep(s) {
                break;
            }
            sample.push(s.to_owned());
            if let Some(loc) = self.line_loc(s) {
                locations.push(loc);
            }
            j += 1;
        }
        (j, locations, sample)
    }

    fn trace(&mut self, i: usize, kind: &'static str, mut message: String) -> usize {
        let first = self.lines[i].clone();
        let mut sample = vec![first.text.clone()];
        let mut locations = Vec::new();
        if let Some(loc) = self.line_loc(&first.text) {
            locations.push(loc);
        }
        let mut j = i + 1;
        while j < self.lines.len() && j < i + 1 + MAX_FRAMES {
            let s = self.text(j).to_owned();
            let st = s.trim();
            let frame = is_stack_frame(&s)
                || st.starts_with("goroutine ")
                || st.starts_with("Caused by:")
                || st.starts_with("--- End of")
                || st.starts_with("[recovered]")
                || kind == KIND_PANIC && (st.is_empty() || st.starts_with("[signal") || st.starts_with("[recovered"));
            if !frame {
                if kind == KIND_EXCEPTION
                    && !st.is_empty()
                    && j == i + 1
                    && !loc_paren().is_match(&s)
                    && st.len() < 300
                    && !reject_log_error().is_match(&s)
                {
                    message = format!("{message} {st}");
                    sample.push(s);
                    j += 1;
                    continue;
                }
                break;
            }
            if sample.len() < MAX_SAMPLE {
                sample.push(s.clone());
            }
            if let Some(loc) = self.line_loc(&s) {
                locations.push(loc);
            }
            j += 1;
        }
        self.add(kind, &message, first, sample, locations);
        j
    }

    fn python(&mut self, i: usize) -> usize {
        let first = self.lines[i].clone();
        let mut sample = vec![first.text.clone()];
        let mut locations = Vec::new();
        let mut j = i + 1;
        while j < self.lines.len() && j < i + 1 + MAX_FRAMES * 2 {
            let s = self.text(j).to_owned();
            if let Some(m) = groups(py_frame(), &s) {
                locations.insert(0, self.loc(&m[1], &m[2], ""));
                sample.push(s);
                j += 1;
                continue;
            }
            if s.starts_with(' ') || s.starts_with('\t') || s.trim().is_empty() {
                j += 1;
                continue;
            }
            break;
        }
        let mut message = "Traceback".to_owned();
        if j < self.lines.len() {
            let exception = self.text(j).trim().to_owned();
            let py_exception =
                re!(r"^([A-Za-z_][\w.]*(?:Error|Exception|Exit|Interrupt|Warning)|AssertionError|KeyError|StopIteration)(?::\s*(.*))?$");
            message = match groups(py_exception, &exception) {
                Some(m) => join_message(&m[1], &m[2]),
                None => exception,
            };
            sample.push(self.text(j).to_owned());
            j += 1;
        }
        if sample.len() > MAX_SAMPLE {
            let tail = sample.split_off(sample.len() - (MAX_SAMPLE - 2));
            sample.truncate(2);
            sample.extend(tail);
        }
        self.add(KIND_EXCEPTION, &message, first, sample, locations);
        j
    }

    fn line_loc(&self, s: &str) -> Option<ErrorLocation> {
        if let Some(m) = groups(py_frame(), s) {
            return Some(self.loc(&m[1], &m[2], ""));
        }
        if let Some(m) = groups(re!(r" in ((?:[A-Za-z]:)?[^\s:]+\.(?:cs|fs|vb)):line (\d+)"), s) {
            return Some(self.loc(&m[1], &m[2], ""));
        }
        if let Some(m) = groups(re!(r"\(([\w$-]+\.(?:java|kt|scala|groovy)):(\d+)\)"), s) {
            return Some(self.loc(&m[1], &m[2], ""));
        }
        groups(loc_paren(), s).map(|m| self.loc(&m[1], &m[2], &m[3]))
    }

    fn loc(&self, file: &str, line: &str, column: &str) -> ErrorLocation {
        let file = file.strip_prefix("file://").unwrap_or(file);
        let file = file.strip_prefix("webpack:///").unwrap_or(file);
        let file = file.strip_prefix("./").unwrap_or(file);
        let mut loc = ErrorLocation { file: file.to_owned(), line: number(line), column: number(column), in_project: false };
        if is_dependency_frame(file) || file.contains("node_modules") || file.contains("/vendor/") {
            return loc;
        }
        let path = Path::new(file);
        let absolute = if path.is_absolute() {
            path.to_path_buf()
        } else {
            let base = if self.scan.workdir.as_os_str().is_empty() { &self.scan.root } else { &self.scan.workdir };
            clean(&base.join(file))
        };
        if self.scan.root.as_os_str().is_empty() {
            return loc;
        }
        if let Some(rel) = within(&self.scan.root, &absolute) {
            if self.file_exists(&absolute) {
                loc.file = rel;
                loc.in_project = true;
                return loc;
            }
            if !self.scan.workdir.as_os_str().is_empty()
                && self.scan.workdir != self.scan.root
                && self.file_exists(&self.scan.root.join(file))
            {
                loc.file = file.replace('\\', "/");
                loc.in_project = true;
            }
        }
        loc
    }

    fn file_exists(&self, path: &Path) -> bool {
        if let Some(known) = self.exists.borrow().get(path) {
            return *known;
        }
        let exists = std::fs::metadata(path).is_ok_and(|meta| !meta.is_dir());
        self.exists.borrow_mut().insert(path.to_path_buf(), exists);
        exists
    }

    fn group(self) -> Vec<ErrorGroup> {
        let mut index: HashMap<String, usize> = HashMap::new();
        let mut out: Vec<ErrorGroup> = Vec::new();
        for block in self.blocks {
            let locations = order_locations(block.locations);
            let fingerprint = fingerprint(block.kind, &block.message, &locations);
            let seen = block.first.time.map(|time| time.to_string()).unwrap_or_default();
            if let Some(&k) = index.get(&fingerprint) {
                out[k].count += 1;
                if !seen.is_empty() {
                    out[k].last_seen = seen;
                }
                continue;
            }
            index.insert(fingerprint.clone(), out.len());
            let new = self.scan.baseline.as_ref().is_some_and(|baseline| !baseline.contains(&fingerprint));
            out.push(ErrorGroup {
                fingerprint,
                kind: block.kind.to_owned(),
                message: block.message,
                count: 1,
                first_seen: seen.clone(),
                last_seen: seen,
                first_id: block.first.id,
                stream: block.first.stream,
                locations,
                sample: block.lines,
                new,
            });
        }
        out.sort_by_key(|group| (kind_rank(&group.kind), group.first_id));
        if self.scan.limit > 0 {
            out.truncate(self.scan.limit);
        }
        out
    }
}

fn fingerprint(kind: &str, message: &str, locations: &[ErrorLocation]) -> String {
    let mut key = format!("{kind}|{}", normalize_message(message));
    if let Some(loc) = locations.iter().find(|loc| loc.in_project) {
        key.push_str(&format!("|{}:{}", loc.file, loc.line));
    }
    let digest = Sha1::digest(key.as_bytes());
    hex::encode(&digest[..6])
}

fn normalize_message(message: &str) -> String {
    let quoted = re!(r#"'[^']*'|"[^"]*"|`[^`]*`"#);
    normalize(&quoted.replace_all(message, "<s>"))
}

fn kind_rank(kind: &str) -> u8 {
    match kind {
        KIND_COMPILE => 0,
        KIND_PANIC => 1,
        KIND_EXCEPTION => 2,
        KIND_TEST => 3,
        KIND_BROWSER => 4,
        KIND_LINT => 5,
        _ => 6,
    }
}

fn order_locations(locations: Vec<ErrorLocation>) -> Vec<ErrorLocation> {
    let mut seen = HashSet::new();
    let (mut project, mut other) = (Vec::new(), Vec::new());
    for loc in locations {
        if loc.file.is_empty() || !seen.insert(format!("{}:{}:{}", loc.file, loc.line, loc.column)) {
            continue;
        }
        if loc.in_project { project.push(loc) } else { other.push(loc) }
    }
    project.extend(other);
    project.truncate(MAX_LOCATIONS);
    project
}
