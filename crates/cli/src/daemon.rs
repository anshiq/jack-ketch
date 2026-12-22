use std::io::{BufRead, Write};

use clap::{Args, Subcommand};
use jk_link::Control;
use serde_json::json;

#[derive(Args)]
pub struct DaemonArgs {
    #[command(subcommand)]
    command: DaemonCommand,
}

#[derive(Subcommand)]
enum DaemonCommand {
    #[command(about = "Start the daemon in the background")]
    Start {
        #[arg(long, help = "also serve the web UI on this loopback address (e.g. 127.0.0.1:7350)")]
        tcp: Option<String>,
    },
    #[command(about = "Stop the daemon and every managed process")]
    Stop {
        #[arg(long, short, help = "do not ask for confirmation")]
        yes: bool,
    },
    #[command(about = "Restart the daemon (stops every managed process)")]
    Restart {
        #[arg(long, short, help = "do not ask for confirmation")]
        yes: bool,
    },
    #[command(about = "Report whether the daemon is running")]
    Status,
    #[command(about = "Start the daemon at login (systemd user service or launchd agent)")]
    Install,
    #[command(about = "Remove the login autostart")]
    Uninstall,
    #[command(about = "Print the end of the daemon log")]
    Logs {
        #[arg(long, short = 'n', default_value_t = 100, help = "number of lines")]
        lines: usize,
    },
}

async fn running_processes(control: &Control) -> usize {
    let client = control.client("cli/daemon");
    client
        .call("SystemService/GetUpdateStatus", json!({}))
        .await
        .ok()
        .and_then(|v| v["runningProcesses"].as_u64())
        .map_or(0, |n| usize::try_from(n).unwrap_or(0))
}

pub async fn confirm_stop(control: &Control, action: &str, yes: bool) -> Result<bool, String> {
    let running = running_processes(control).await;
    if yes || running == 0 {
        return Ok(true);
    }
    if !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        return Err(format!("{action} stops {running} managed process(es); pass --yes to confirm"));
    }
    print!("{action} stops {running} managed process(es). Continue? [y/N] ");
    std::io::stdout().flush().map_err(|err| err.to_string())?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer).map_err(|err| err.to_string())?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes"))
}

pub async fn run(args: DaemonArgs) -> Result<(), String> {
    let control = Control::user();
    match args.command {
        DaemonCommand::Start { tcp } => {
            if let Some(address) = &tcp {
                control.set_wanted_tcp(Some(address)).map_err(|err| err.to_string())?;
            }
            if control.is_running().await {
                if let Some(address) = tcp {
                    let reply = control
                        .client("cli/daemon")
                        .call("SystemService/EnableTCP", json!({"addr": address}))
                        .await
                        .map_err(|err| err.to_string())?;
                    println!("daemon already running; web listener on {}", reply["addr"].as_str().unwrap_or(&address));
                } else {
                    println!("daemon already running");
                }
                return Ok(());
            }
            control.ensure().await.map_err(|err| err.to_string())?;
            println!("daemon started (socket {})", control.socket().display());
            Ok(())
        }
        DaemonCommand::Stop { yes } => {
            if !control.is_running().await {
                println!("daemon not running");
                return Ok(());
            }
            if !confirm_stop(&control, "Stopping the daemon", yes).await? {
                return Err("aborted".into());
            }
            let pid = control.stop().await?;
            if control.wait_stopped(pid).await {
                println!("daemon stopped");
                Ok(())
            } else {
                Err(format!("daemon (pid {pid}) did not stop within 30s"))
            }
        }
        DaemonCommand::Restart { yes } => {
            if control.is_running().await && !confirm_stop(&control, "Restarting the daemon", yes).await? {
                return Err("aborted".into());
            }
            control.restart().await?;
            println!("daemon restarted (socket {})", control.socket().display());
            Ok(())
        }
        DaemonCommand::Status => {
            if !control.is_running().await {
                println!("daemon: not running (socket {})", control.socket().display());
                return Err("daemon not running".into());
            }
            let client = control.client("cli/daemon");
            let health = client.call("SystemService/Health", json!({})).await.map_err(|err| err.to_string())?;
            let update = client.call("SystemService/GetUpdateStatus", json!({})).await.unwrap_or_default();
            println!(
                "daemon: running, version {}, pid {}",
                health["version"].as_str().unwrap_or_default(),
                control.pid().map_or_else(|| "?".to_owned(), |p| p.to_string())
            );
            println!("socket: {}", control.socket().display());
            println!("uptime: {}s", health["uptimeSeconds"].as_u64().unwrap_or_default());
            println!("web listener: {}", health["tcpAddr"].as_str().filter(|a| !a.is_empty()).unwrap_or("off"));
            println!("managed processes running: {}", update["runningProcesses"].as_u64().unwrap_or_default());
            if let Some(notice) = update["notice"].as_str().filter(|n| !n.is_empty()) {
                println!("{notice}");
            }
            Ok(())
        }
        DaemonCommand::Install => install_autostart(),
        DaemonCommand::Uninstall => uninstall_autostart(),
        DaemonCommand::Logs { lines } => {
            let path = control.paths().daemon_log();
            let text = std::fs::read_to_string(&path).map_err(|err| format!("{}: {err}", path.display()))?;
            let all: Vec<&str> = text.lines().collect();
            for line in &all[all.len().saturating_sub(lines)..] {
                println!("{line}");
            }
            Ok(())
        }
    }
}

const LAUNCHD_LABEL: &str = "dev.jack-ketch.jackketchd";

const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

pub fn autostart_unit() -> Option<std::path::PathBuf> {
    if cfg!(windows) {
        return Some(std::path::PathBuf::from(format!(r"{RUN_KEY}\jackketchd")));
    }
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from)?;
    if cfg!(target_os = "macos") {
        return Some(home.join("Library").join("LaunchAgents").join(format!("{LAUNCHD_LABEL}.plist")));
    }
    let config =
        std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()).map_or_else(|| home.join(".config"), std::path::PathBuf::from);
    Some(config.join("systemd").join("user").join("jackketchd.service"))
}

fn systemd_quote(arg: &str) -> String {
    let arg = arg.replace('%', "%%").replace('$', "$$");
    if arg.contains([' ', '\t', '"', '\\', '\'']) { format!("\"{}\"", arg.replace('\\', "\\\\").replace('"', "\\\"")) } else { arg }
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn run_tool(program: &str, args: &[&str]) -> Result<(), String> {
    let output = std::process::Command::new(program).args(args).output().map_err(|err| format!("{program}: {err}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!("{program} {}: {}", args.join(" "), String::from_utf8_lossy(&output.stderr).trim()))
    }
}

fn write_unit(path: &std::path::Path, text: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|err| err.to_string())?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text).map_err(|err| err.to_string())?;
    std::fs::rename(&tmp, path).map_err(|err| err.to_string())
}

fn install_autostart() -> Result<(), String> {
    let binary = Control::binary().map_err(|err| err.to_string())?;
    if cfg!(windows) {
        let command = format!("\"{}\" --foreground", binary.display());
        run_tool("reg", &["add", RUN_KEY, "/v", "jackketchd", "/t", "REG_SZ", "/d", &command, "/f"])?;
        println!("autostart installed: {RUN_KEY} -> jackketchd");
        println!("it takes effect at the next login; `jack-ketch daemon start` starts it now");
        return Ok(());
    }
    let path = autostart_unit().ok_or("HOME is not set")?;
    let argv = [binary.display().to_string(), "--foreground".into()];
    if cfg!(target_os = "macos") {
        let args: String = argv.iter().map(|a| format!("<string>{}</string>", xml_escape(a))).collect();
        let plist = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n  <key>Label</key><string>{LAUNCHD_LABEL}</string>\n  <key>ProgramArguments</key>\n  <array>{args}</array>\n  <key>RunAtLoad</key><true/>\n  <key>KeepAlive</key>\n  <dict><key>SuccessfulExit</key><false/></dict>\n</dict>\n</plist>\n"
        );
        write_unit(&path, &plist)?;
        run_tool("launchctl", &["load", &path.display().to_string()])?;
    } else {
        let exec: Vec<String> = argv.iter().map(|a| systemd_quote(a)).collect();
        let unit = format!(
            "[Unit]\nDescription=jack-ketch daemon (1 per OS user)\nDocumentation=https://github.com/anshiq/jack-ketch\n\n[Service]\nType=simple\nKillMode=mixed\nDelegate=yes\nRestart=on-failure\nRestartSec=1s\nExecStart={}\n\n[Install]\nWantedBy=default.target\n",
            exec.join(" ")
        );
        write_unit(&path, &unit)?;
        run_tool("systemctl", &["--user", "daemon-reload"])?;
        run_tool("systemctl", &["--user", "enable", "jackketchd.service"])?;
    }
    println!("autostart installed: {}", path.display());
    println!("it takes effect at the next login; `jack-ketch daemon start` starts it now");
    Ok(())
}

fn uninstall_autostart() -> Result<(), String> {
    if cfg!(windows) {
        if run_tool("reg", &["query", RUN_KEY, "/v", "jackketchd"]).is_err() {
            println!("autostart not installed");
            return Ok(());
        }
        run_tool("reg", &["delete", RUN_KEY, "/v", "jackketchd", "/f"])?;
        println!("autostart removed: {RUN_KEY} -> jackketchd");
        return Ok(());
    }
    let path = autostart_unit().ok_or("HOME is not set")?;
    if !path.exists() {
        println!("autostart not installed");
        return Ok(());
    }
    if cfg!(target_os = "macos") {
        let _ = run_tool("launchctl", &["unload", &path.display().to_string()]);
    } else {
        let _ = run_tool("systemctl", &["--user", "disable", "jackketchd.service"]);
    }
    std::fs::remove_file(&path).map_err(|err| err.to_string())?;
    if !cfg!(target_os = "macos") {
        let _ = run_tool("systemctl", &["--user", "daemon-reload"]);
    }
    println!("autostart removed: {}", path.display());
    Ok(())
}
