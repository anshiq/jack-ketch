use std::collections::HashSet;

use jk_proto::api::TestSummary;

use crate::errors::{ErrLine, pytest_fail};
use crate::text::{groups, number, re, strip_ansi};

const MAX_FAILURES: usize = 25;

fn count_pattern() -> &'static regex::Regex {
    re!(r"(\d+)\s+(passed|passing|failed|failing|failures?|errors?|skipped|pending|todo|ignored|xfailed|xpassed|deselected|total)\b")
}

fn fill_counts(summary: &mut TestSummary, text: &str) {
    for caps in count_pattern().captures_iter(text) {
        let n: u64 = number(&caps[1]);
        match &caps[2] {
            "passed" | "passing" | "xpassed" => summary.passed += n,
            "failed" | "failing" | "failure" | "failures" | "error" | "errors" => summary.failed += n,
            "skipped" | "pending" | "todo" | "ignored" | "xfailed" | "deselected" => summary.skipped += n,
            "total" => summary.total = n,
            _ => {}
        }
    }
}

fn framework(summary: &Option<TestSummary>, name: &str) -> bool {
    summary.as_ref().is_some_and(|s| s.framework == name)
}

fn fresh<'a>(summary: &'a mut Option<TestSummary>, name: &str) -> &'a mut TestSummary {
    summary.insert(TestSummary { framework: name.to_owned(), ..TestSummary::default() })
}

fn keep<'a>(summary: &'a mut Option<TestSummary>, name: &str) -> &'a mut TestSummary {
    if !framework(summary, name) {
        return fresh(summary, name);
    }
    summary.get_or_insert_with(TestSummary::default)
}

pub fn summarize_tests(lines: &[ErrLine]) -> Option<TestSummary> {
    let jest = re!(r"^Tests:\s+(.+)$");
    let vitest = re!(r"^\s*Tests\s+(.+?)(?:\s+\((\d+)\))?\s*$");
    let pytest = re!(r"^=+ (.*\b(?:passed|failed|error|errors|skipped|xfailed|deselected)\b.*) in [\d.]+s(?: \(.*\))? =+$");
    let cargo = re!(r"^test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored");
    let mocha_passing = re!(r"^\s+(\d+) passing\b");
    let mocha_failing = re!(r"^\s+(\d+) failing\b");
    let mocha_pending = re!(r"^\s+(\d+) pending\b");
    let dotnet = re!(r"^\s*(?:Passed|Failed)!\s+-\s+Failed:\s+(\d+),\s+Passed:\s+(\d+),\s+Skipped:\s+(\d+),\s+Total:\s+(\d+)");
    let rspec = re!(r"^(\d+) examples?, (\d+) failures?(?:, (\d+) pending)?");
    let phpunit = re!(
        r"^(?:OK \((\d+) tests?|Tests: (\d+), Assertions: \d+(?:, (?:Failures|Errors): (\d+))?(?:, (?:Failures|Errors): (\d+))?(?:, Skipped: (\d+))?)"
    );
    let go_pass = re!(r"^\s*--- PASS: (\S+)");
    let go_fail = re!(r"^\s*--- FAIL: (\S+)");
    let go_skip = re!(r"^\s*--- SKIP: (\S+)");
    let go_pkg_fail = re!(r"^FAIL\s+(\S+)\s");
    let go_pkg_ok = re!(r"^ok\s+\S+\s");
    let jest_fail_name = re!(r"^\s*● (.+)$");
    let xunit_fail = re!(r"^\s*Failed (\S+) \[");

    let mut summary: Option<TestSummary> = None;
    let (mut go_passed, mut go_failed, mut go_skipped) = (0u64, 0u64, 0u64);
    let mut go_failures = Vec::new();
    let mut go_seen = false;
    let mut failures = Vec::new();

    for line in lines {
        let stripped = strip_ansi(&line.text);
        let t = stripped.trim_end_matches('\r');
        if let Some(m) = groups(jest, t) {
            fill_counts(fresh(&mut summary, "jest"), &m[1]);
        } else if t.trim().starts_with("Tests ")
            && vitest.is_match(t)
            && (t.contains('|') || t.contains('('))
            && count_pattern().is_match(t)
            && let Some(m) = groups(vitest, t)
        {
            let s = fresh(&mut summary, "vitest");
            fill_counts(s, &m[1]);
            if !m[2].is_empty() {
                s.total = number(&m[2]);
            }
        } else if let Some(m) = groups(pytest, t) {
            fill_counts(fresh(&mut summary, "pytest"), &m[1]);
        } else if let Some(m) = groups(cargo, t) {
            let s = keep(&mut summary, "cargo");
            s.passed += number::<u64>(&m[1]);
            s.failed += number::<u64>(&m[2]);
            s.skipped += number::<u64>(&m[3]);
        } else if let Some(m) = groups(dotnet, t) {
            let s = keep(&mut summary, "dotnet");
            s.failed += number::<u64>(&m[1]);
            s.passed += number::<u64>(&m[2]);
            s.skipped += number::<u64>(&m[3]);
            s.total += number::<u64>(&m[4]);
        } else if let Some(m) = groups(rspec, t) {
            let s = fresh(&mut summary, "rspec");
            s.total = number(&m[1]);
            s.failed = number(&m[2]);
            s.skipped = number(&m[3]);
            s.passed = s.total.saturating_sub(s.failed + s.skipped);
        } else if let Some(m) = groups(phpunit, t) {
            let s = fresh(&mut summary, "phpunit");
            if m[1].is_empty() {
                s.total = number(&m[2]);
                s.failed = number::<u64>(&m[3]) + number::<u64>(&m[4]);
                s.skipped = number(&m[5]);
                s.passed = s.total.saturating_sub(s.failed + s.skipped);
            } else {
                s.total = number(&m[1]);
                s.passed = s.total;
            }
        } else if let Some(m) = groups(mocha_passing, t) {
            keep(&mut summary, "mocha").passed = number(&m[1]);
        } else if framework(&summary, "mocha")
            && let Some(m) = groups(mocha_failing, t)
        {
            keep(&mut summary, "mocha").failed = number(&m[1]);
        } else if framework(&summary, "mocha")
            && let Some(m) = groups(mocha_pending, t)
        {
            keep(&mut summary, "mocha").skipped = number(&m[1]);
        } else if go_pass.is_match(t) {
            go_seen = true;
            go_passed += 1;
        } else if let Some(m) = groups(go_fail, t) {
            go_seen = true;
            go_failed += 1;
            go_failures.push(m[1].clone());
        } else if go_skip.is_match(t) {
            go_seen = true;
            go_skipped += 1;
        } else if go_pkg_fail.is_match(t) || go_pkg_ok.is_match(t) {
            go_seen = true;
        }
        if let Some(m) = groups(jest_fail_name, t)
            && !m[1].contains("Console")
        {
            failures.push(m[1].trim().to_owned());
        }
        if let Some(m) = groups(pytest_fail(), t) {
            failures.push(format!("{}::{}", m[1], m[2]));
        }
        if let Some(m) = groups(xunit_fail, t) {
            failures.push(m[1].clone());
        }
    }
    if summary.is_none() && go_seen {
        summary = Some(TestSummary {
            framework: "go".into(),
            passed: go_passed,
            failed: go_failed,
            skipped: go_skipped,
            ..TestSummary::default()
        });
        failures.extend(go_failures);
    }
    let mut summary = summary?;
    if summary.total == 0 {
        summary.total = summary.passed + summary.failed + summary.skipped;
    }
    let mut seen = HashSet::new();
    for failure in failures {
        if summary.failures.len() >= MAX_FAILURES {
            break;
        }
        if seen.insert(failure.clone()) {
            summary.failures.push(failure);
        }
    }
    Some(summary)
}
