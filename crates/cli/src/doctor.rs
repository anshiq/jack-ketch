use std::path::Path;
use std::time::Duration;

use clap::Args;
use jk_integrate::Scope;
use jk_link::Control;
use serde::Serialize;
use serde_json::json;

#[derive(Args)]
pub struct DoctorArgs {
    #[arg(long, help = "machine-readable output")]
    json: bool,
    #[arg(long, help = "repair permissions where safe")]
    fix: bool,
}

#[derive(Serialize)]
struct Check {
    name: String,
    ok: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    detail: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    fix: String,
}

struct Report(Vec<Check>);

impl Report {
    fn add(&mut self, name: impl Into<String>, ok: bool, detail: impl Into<String>, fix: impl Into<String>) {
        self.0.push(Check { name: name.into(), ok, detail: detail.into(), fix: fix.into() });
    }

    #[cfg(unix)]
    fn mode(&mut self, name: &str, path: &Path, want: u32, repair: bool, missing: &str) {
        use std::os::unix::fs::PermissionsExt;
        let Ok(meta) = std::fs::metadata(path) else {
            if !missing.is_empty() {
                self.add(name, false, "missing", missing);
            }
            return;
        };
        let mode = meta.permissions().mode() & 0o777;
        let mut ok = mode == want;
        let mut detail = format!("mode {mode:o}");
        if !ok && repair && std::fs::set_permissions(path, std::fs::Permissions::from_mode(want)).is_ok() {
            ok = true;
            detail.push_str(" (fixed)");
        }
        self.add(name, ok, detail, format!("chmod {want:o} {}", path.display()));
    }

    #[cfg(not(unix))]
    fn mode(&mut self, name: &str, path: &Path, _want: u32, _repair: bool, missing: &str) {
        if path.exists() {
            self.add(name, true, "present", "");
        } else if !missing.is_empty() {
            self.add(name, false, "missing", missing);
        }
    }
}

async fn checks(repair: bool) -> Vec<Check> {
    let control = Control::user();
    let paths = control.paths().clone();
    let mut report = Report(Vec::new());
    if !cfg!(windows) && control.socket().exists() {
        report.mode("daemon-socket", control.socket(), 0o600, repair, "");
    } else if !cfg!(windows) {
        report.add("daemon-socket", false, "not present (daemon not running?)", "jack-ketch daemon start");
    }
    for (name, dir) in [("runtime-dir", &paths.runtime), ("data-dir", &paths.data), ("config-dir", &paths.config)] {
        report.mode(name, dir, 0o700, repair, "start the daemon once to create dirs");
    }
    if paths.token_file().exists() {
        report.mode("token-file", &paths.token_file(), 0o600, repair, "");
    }
    let client = control.client("cli/doctor");
    match client.call_within("SystemService/GetVersion", json!({}), Duration::from_secs(5)).await {
        Err(err) => report.add("daemon-reachable", false, err.to_string(), "jack-ketch daemon start"),
        Ok(version) => {
            report.add("daemon-reachable", true, control.socket().display().to_string(), "");
            let running = version["daemonVersion"].as_str().unwrap_or_default();
            let want = env!("CARGO_PKG_VERSION");
            if running == want {
                report.add("daemon-version", true, running, "");
            } else {
                report.add("daemon-version", false, format!("{running} (want {want})"), "jack-ketch daemon restart");
            }
        }
    }
    match Control::binary() {
        Ok(path) => report.add("daemon-binary", true, path.display().to_string(), ""),
        Err(err) => report.add("daemon-binary", false, err.to_string(), "install jackketchd next to the jack-ketch binary"),
    }
    match std::fs::read_to_string(paths.tcp_addr_file()).ok().map(|t| t.trim().to_owned()).filter(|t| !t.is_empty()) {
        None => report.add("web-listener", true, "off (jack-ketch web turns it on)", ""),
        Some(address) => {
            let reachable =
                tokio::time::timeout(Duration::from_secs(2), tokio::net::TcpStream::connect(&address)).await.is_ok_and(|r| r.is_ok());
            if reachable {
                report.add("web-listener", true, address, "");
            } else {
                report.add("web-listener", false, format!("{address} (not reachable)"), "jack-ketch web");
            }
        }
    }
    let project = crate::integrate::default_project("");
    let harnesses = tokio::task::spawn_blocking(move || {
        jk_integrate::harnesses()
            .into_iter()
            .filter(|h| h.tier == 1)
            .map(|h| jk_integrate::report(&h, &project))
            .filter(|r| r.detection.detected)
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    for item in harnesses {
        let user = item.scopes.iter().find(|s| s.scope == Scope::User);
        let status = user.map(|s| s.status.as_str()).unwrap_or_default();
        let problems: Vec<String> = user.into_iter().flat_map(|s| s.entries.iter().flat_map(|e| e.problems.clone())).collect();
        let install = format!("jack-ketch integrate install {}", item.id);
        if let Some(instructions) = &item.instructions
            && matches!(status, "installed" | "outdated")
        {
            if !instructions.installed {
                report.add(
                    format!("instructions:{}", item.id),
                    true,
                    format!("agent instructions not added to {} ({install})", instructions.path),
                    "",
                );
            } else if !instructions.up_to_date {
                report.add(
                    format!("instructions:{}", item.id),
                    false,
                    format!("agent instructions outdated in {}", instructions.path),
                    install.clone(),
                );
            }
        }
        let name = format!("integration:{}", item.id);
        match status {
            "installed" => report.add(name, true, "connected", ""),
            "outdated" => report.add(name, false, "outdated", install),
            "broken" => report.add(name, false, problems.join("; "), install),
            "absent" => report.add(name, true, format!("not connected ({install})"), ""),
            _ => report.add(name, true, "n/a", ""),
        }
    }
    if cfg!(target_os = "linux")
        && let Some(unit) = crate::daemon::autostart_unit()
        && unit.exists()
    {
        let state = std::process::Command::new("systemctl")
            .args(["--user", "is-active", "jackketchd.service"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .unwrap_or_else(|err| err.to_string());
        report.add("autostart", state == "active", state, "systemctl --user enable --now jackketchd.service");
    }
    report.0
}

pub async fn run(args: DoctorArgs) -> Result<(), String> {
    let checks = checks(args.fix).await;
    if args.json {
        println!("{}", serde_json::to_string(&checks).map_err(|err| err.to_string())?);
        return Ok(());
    }
    let mut failed = 0;
    for check in &checks {
        println!("[{}] {} {}", if check.ok { "ok" } else { "FAIL" }, check.name, check.detail);
        if !check.ok {
            failed += 1;
            if !check.fix.is_empty() {
                println!("      fix: {}", check.fix);
            }
        }
    }
    if failed > 0 { Err(format!("{failed} check(s) failed")) } else { Ok(()) }
}
