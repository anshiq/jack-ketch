fn lines(text: &str) -> Vec<&str> {
    if text.is_empty() { Vec::new() } else { text.strip_suffix('\n').unwrap_or(text).split('\n').collect() }
}

pub fn unified(path: &str, before: &str, after: &str) -> String {
    let (a, b) = (lines(before), lines(after));
    let mut prefix = 0;
    while prefix < a.len() && prefix < b.len() && a[prefix] == b[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < a.len() - prefix && suffix < b.len() - prefix && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix] {
        suffix += 1;
    }
    if prefix == a.len() && prefix == b.len() {
        return String::new();
    }
    let start = prefix.saturating_sub(3);
    let (end_a, end_b) = (a.len() - suffix, b.len() - suffix);
    let (tail_a, tail_b) = ((end_a + 3).min(a.len()), (end_b + 3).min(b.len()));
    let old_start = if a.is_empty() { 0 } else { start + 1 };
    let mut out = format!("--- {path}\n+++ {path}\n@@ -{old_start},{} +{},{} @@\n", tail_a - start, start + 1, tail_b - start);
    for line in &a[start..prefix] {
        out.push_str(&format!(" {line}\n"));
    }
    for line in &a[prefix..end_a] {
        out.push_str(&format!("-{line}\n"));
    }
    for line in &b[prefix..end_b] {
        out.push_str(&format!("+{line}\n"));
    }
    for line in &a[end_a..tail_a] {
        out.push_str(&format!(" {line}\n"));
    }
    out
}
