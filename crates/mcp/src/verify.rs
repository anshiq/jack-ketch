use std::time::Duration;

use jk_proto::api::{ErrorGroup, GetErrorsResult, RunChecksResult, WaitForLogResult};
use serde::Serialize;
use serde_json::{Value, json};

use crate::session::Call;
use crate::tools::{Tools, failed_status, int, parse, text, truncate_line};

#[derive(Serialize, Default)]
struct Step {
    step: String,
    ok: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    detail: String,
}

#[derive(Serialize, Default)]
struct Report {
    verdict: String,
    summary: String,
    process_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    instance_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    status: String,
    steps: Vec<Step>,
    #[serde(skip_serializing_if = "Option::is_none")]
    wait: Option<WaitForLogResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    checks: Option<RunChecksResult>,
    new_errors: Vec<ErrorGroup>,
    #[serde(rename = "still_failing_errors", skip_serializing_if = "is_zero")]
    old_errors: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    diagnosis: Option<jk_proto::api::Diagnosis>,
    #[serde(skip_serializing_if = "String::is_empty")]
    cursor: String,
    baseline: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    hint: String,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

impl Report {
    fn step(&mut self, step: &str, ok: bool, detail: impl Into<String>) {
        self.steps.push(Step { step: step.into(), ok, detail: detail.into() });
    }
}

fn option(args: &serde_json::Map<String, Value>, key: &str) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(true)
}

async fn finish(tools: &Tools, mut out: Report) -> Report {
    if let Ok(status) = tools.status(&out.process_id).await {
        out.instance_id.clone_from(&status.instance_id);
        out.status.clone_from(&status.status);
        if out.verdict != "pass" && failed_status(&status) {
            out.diagnosis = tools.diagnosis(&out.process_id).await;
        }
    }
    if out.baseline.is_empty() {
        return out;
    }
    let body = json!({"processId": out.process_id, "since": out.baseline, "baseline": out.baseline});
    let Ok(reply) = tools.bridge.call_for("ProcessService/GetErrors", body, Duration::from_secs(15)).await else { return out };
    let errors: GetErrorsResult = parse(reply);
    out.cursor = errors.cursor;
    for group in errors.groups {
        if group.new {
            out.new_errors.push(group);
        } else {
            out.old_errors += 1;
        }
    }
    if out.verdict != "pass" && !out.new_errors.is_empty() && out.hint.is_empty() {
        out.hint = "Fix new_errors first; each lists file and line. Then call verify_change again.".into();
    }
    out
}

async fn fail(tools: &Tools, mut out: Report, step: &str, detail: String) -> Value {
    out.summary = format!("{step} failed: {detail}");
    out.step(step, false, detail);
    to_value(finish(tools, out).await)
}

fn to_value(report: Report) -> Value {
    serde_json::to_value(report).unwrap_or_default()
}

pub async fn run(tools: &Tools, call: &Call) -> Value {
    let args = &call.args;
    let id = text(args, "process_id");
    let mut out = Report { process_id: id.clone(), verdict: "fail".into(), ..Report::default() };
    match tools.bridge.call_for("LogService/GetLogs", json!({"process_id": id, "lines": 1}), Duration::from_secs(15)).await {
        Ok(reply) => out.baseline = reply["cursor"].as_str().unwrap_or_default().to_owned(),
        Err(err) => {
            out.summary.clone_from(&err);
            out.step("locate process", false, err);
            return to_value(out);
        }
    }
    let restart = option(args, "restart");
    let (contains, pattern) = (text(args, "wait_contains"), text(args, "wait_pattern"));
    if !restart && contains.is_empty() && pattern.is_empty() {
        return fail(
            tools,
            out,
            "wait",
            "restart=false needs wait_contains or wait_pattern: the line the dev server prints after it rebuilds".into(),
        )
        .await;
    }
    if restart {
        if let Err(err) = tools.bridge.call("ProcessService/Restart", json!({"processId": id})).await {
            return fail(tools, out, "restart", err).await;
        }
        out.step("restart", true, "");
    }
    let requested = u64::try_from(int(args, "timeout_ms")).unwrap_or_default();
    let (effective, clamped) = tools.limits.clamp(if requested == 0 { 60_000 } else { requested });
    let progress = call.progress(Duration::from_millis(effective), format!("waiting for {id} to pick up the change"));
    let ready = contains.is_empty() && pattern.is_empty();
    let since = if ready { "instance".to_owned() } else { out.baseline.clone() };
    let body = json!({
        "process_id": id, "contains": contains, "pattern": pattern, "fail_pattern": text(args, "fail_pattern"),
        "ready": ready, "timeout_ms": effective, "since": since,
    });
    let waited = tools.wait_for_log(body, effective).await;
    if let Err(err) = &waited
        && ready
        && err.contains("no readiness")
    {
        let settle = match int(args, "settle_ms") {
            n if n <= 0 => 2000,
            n => u64::try_from(n).unwrap_or(2000),
        };
        let exit = tools.wait_for_exit(&id, settle).await;
        progress.stop();
        match exit {
            Err(err) => return fail(tools, out, "start", err).await,
            Ok(exit) if !exit.timeout => return fail(tools, out, "start", "the process exited during startup".into()).await,
            Ok(_) => out.step("start", true, format!("stayed up for {settle}ms (no readiness line configured)")),
        }
    } else {
        progress.stop();
        let found = match waited {
            Ok(found) => found,
            Err(err) => return fail(tools, out, "wait", err).await,
        };
        let line = found.entry.as_ref().map(|e| e.line.clone()).unwrap_or_default();
        if found.failed {
            out.wait = Some(found);
            return fail(tools, out, "wait", format!("fail line appeared: {}", truncate_line(&line, 200))).await;
        }
        if found.exited {
            out.wait = Some(found);
            return fail(tools, out, "wait", "the process exited before the change went live".into()).await;
        }
        if found.timeout {
            let mut message = format!("no matching line within {effective}ms");
            if clamped {
                message.push_str(&format!(
                    " (per-call limit for this client; call wait_for_log with since=\"{}\" to keep waiting)",
                    found.cursor
                ));
            }
            out.wait = Some(found);
            return fail(tools, out, "wait", message).await;
        }
        out.wait = Some(found);
        out.step("wait", true, truncate_line(&line, 200));
    }
    if option(args, "checks") {
        match tools.bridge.call_for("ProcessService/RunChecks", json!({"processId": id}), Duration::from_secs(300)).await {
            Err(err) => out.step("checks", true, format!("skipped: {err}")),
            Ok(reply) => {
                let checks: RunChecksResult = parse(reply);
                if checks.results.is_empty() {
                    out.step("checks", true, "no saved checks; probe the changed behaviour and save it with save_run_config(checks=[...])");
                } else if checks.failed > 0 {
                    let names: Vec<String> = checks
                        .results
                        .iter()
                        .filter(|r| !r.ok)
                        .map(|r| if r.name.is_empty() { r.url.clone() } else { r.name.clone() })
                        .collect();
                    let detail = format!("{} of {} failed: {}", checks.failed, checks.passed + checks.failed, names.join(", "));
                    out.checks = Some(checks);
                    return fail(tools, out, "checks", detail).await;
                } else {
                    out.step("checks", true, format!("{} passed", checks.passed));
                    out.checks = Some(checks);
                }
            }
        }
    }
    let mut out = finish(tools, out).await;
    if let Some(first) = out.new_errors.first() {
        let place = first.locations.first().map(|l| format!(" at {}:{}", l.file, l.line)).unwrap_or_default();
        out.summary =
            format!("{} new error group(s) after the change, first: {}{place}", out.new_errors.len(), truncate_line(&first.message, 160));
        out.verdict = "fail".into();
        let summary = out.summary.clone();
        out.step("errors", false, summary);
        return to_value(out);
    }
    out.step("errors", true, "no new errors");
    out.verdict = "pass".into();
    out.summary = match &out.checks {
        Some(checks) => format!("the change is live, {} check(s) passed and no new errors appeared", checks.passed),
        None => "the change is live and no new errors appeared".into(),
    };
    to_value(out)
}
