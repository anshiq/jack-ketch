pub const START: &str = "<!-- JACK-KETCH_START -->";
pub const END: &str = "<!-- JACK-KETCH_END -->";
pub const BODY: &str = "## jack-ketch

jack-ketch runs and supervises this project's development processes. Use its MCP tools for dev servers, watchers, workers, and app-tied builds, tests and migrations; a process started in your shell has no captured logs, readiness detection, health checks or restart supervision.

1. Call list_processes first; re-attach to a running instance instead of starting a duplicate.
2. Call list_apps, then start_process(app=..., mode=...); keep the returned process_id.
3. Confirm readiness with wait_for_log(process_id, ready=true) or start_process(..., timeout_ms=...).
4. On failure use get_errors (grouped errors with file and line), process_status and diagnose_process before paging get_logs. Results carry a cursor; pass it as since to read only new lines.
5. After a code change call verify_change(process_id): it restarts (or, with restart=false, waits for a hot reload), runs saved checks and reports only new errors. For hot-reloading dev servers wait with since=\"now\" so an old line cannot match. Use probe or run_checks for specific behaviour.
6. When a result carries save_suggestion, ask the user before saving it as an app mode.
7. For authenticated endpoints call list_credentials and use probe (the default profile is attached automatically, or credential=<name>); never ask for or look for secret values. If a result carries credential_hint, tell the user to update the profile on the web UI's Credentials page.
8. If a result carries update_notice, tell the user before anything restarts the daemon: restarting stops every managed process.

Do not use jack-ketch for one-off shell commands (ls, cat, grep, git, docker, kubectl, package managers); use your own tools for those.";

pub fn block() -> String {
    format!("{START}\n\n{BODY}\n\n{END}\n")
}

pub fn find(text: &str, from: usize) -> Result<Option<(usize, usize)>, String> {
    let rest = &text[from..];
    let start = rest.find(START);
    let end = rest.find(END);
    let Some(start) = start else {
        return if end.is_some() { Err(format!("found {END} without {START}")) } else { Ok(None) };
    };
    if end.is_some_and(|e| e < start) {
        return Err(format!("found {END} without {START}"));
    }
    let start = from + start;
    let after = start + START.len();
    let close = text[after..].find(END).ok_or_else(|| format!("found {START} without {END}"))?;
    Ok(Some((start, after + close + END.len())))
}

fn join(left: &str, right: &str) -> String {
    let trimmed_left = left.trim_end_matches('\n');
    let trimmed_right = right.trim_start_matches('\n');
    if trimmed_left.is_empty() {
        return trimmed_right.to_owned();
    }
    if trimmed_right.is_empty() {
        return format!("{trimmed_left}\n");
    }
    let gap = (left.len() - trimmed_left.len()).max(right.len() - trimmed_right.len()).max(1);
    format!("{trimmed_left}{}{trimmed_right}", "\n".repeat(gap))
}

pub fn strip(text: &str) -> Result<(String, bool), String> {
    let mut ranges = Vec::new();
    let mut pos = 0;
    while let Some((start, end)) = find(text, pos)? {
        ranges.push((start, end));
        pos = end;
    }
    if ranges.is_empty() {
        return Ok((text.to_owned(), false));
    }
    let mut out = text.to_owned();
    for (start, end) in ranges.into_iter().rev() {
        out = join(&out[..start], &out[end..]);
    }
    Ok((out, true))
}

pub fn upsert(text: &str) -> Result<String, String> {
    let block = block();
    let Some((start, end)) = find(text, 0)? else {
        let trimmed = text.trim_end_matches('\n');
        return Ok(if trimmed.is_empty() { block } else { format!("{trimmed}\n\n{block}") });
    };
    let tail = &text[end..];
    let (rest, _) = strip(tail)?;
    let mut out = format!("{}{}{rest}", &text[..start], block.trim_end_matches('\n'));
    if !tail.is_empty() && rest.is_empty() {
        out.push('\n');
    }
    Ok(out)
}

pub fn up_to_date(text: &str) -> Option<bool> {
    let (start, end) = find(text, 0).ok()??;
    Some(text[start..end] == *block().trim_end_matches('\n'))
}
