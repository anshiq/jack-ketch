use std::path::Path;
use std::time::{Duration, Instant};

use clap::{Args, Subcommand};
use jk_link::Control;
use serde_json::json;
use tokio::net::TcpStream;

const DEFAULT_ADDR: &str = "127.0.0.1:7350";

#[derive(Args)]
pub struct WebArgs {
    #[command(subcommand)]
    command: Option<WebCommand>,
    #[arg(long, global = true, help = "override the address shown in the URL")]
    addr: Option<String>,
    #[arg(long, global = true, help = "ensure the daemon web listener on this address")]
    tcp: Option<String>,
    #[arg(long = "no-open", global = true, help = "print the URL without opening the browser")]
    no_open: bool,
}

#[derive(Subcommand)]
enum WebCommand {
    #[command(about = "Print the web UI token URL and open the browser")]
    Open,
    #[command(about = "Report daemon, web listener and token reachability")]
    Status,
}

fn tcp_addr_file(control: &Control) -> Option<String> {
    let text = std::fs::read_to_string(control.paths().tcp_addr_file()).ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

async fn reachable(address: &str, timeout: Duration) -> bool {
    tokio::time::timeout(timeout, TcpStream::connect(address)).await.is_ok_and(|r| r.is_ok())
}

fn read_or_create_token(path: &Path) -> Result<String, String> {
    if let Ok(text) = std::fs::read_to_string(path)
        && !text.trim().is_empty()
    {
        return Ok(text.trim().to_owned());
    }
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|err| err.to_string())?;
    let token = hex::encode(bytes);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|err| err.to_string())?;
    }
    std::fs::write(path, format!("{token}\n")).map_err(|err| err.to_string())?;
    #[cfg(unix)]
    std::fs::set_permissions(path, <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o600))
        .map_err(|err| err.to_string())?;
    Ok(token)
}

async fn ensure_listener(control: &Control, want: &str) -> Result<String, String> {
    if let Some(address) = tcp_addr_file(control)
        && reachable(&address, Duration::from_secs(2)).await
    {
        return Ok(address);
    }
    control.set_wanted_tcp(Some(want)).map_err(|err| err.to_string())?;
    if control.is_running().await {
        let reply =
            control.client("cli/web").call("SystemService/EnableTCP", json!({"addr": want})).await.map_err(|err| err.to_string())?;
        if let Some(address) = reply["addr"].as_str().filter(|a| !a.is_empty()) {
            return Ok(address.to_owned());
        }
    } else {
        control.ensure().await.map_err(|err| err.to_string())?;
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Some(address) = tcp_addr_file(control)
            && reachable(&address, Duration::from_millis(500)).await
        {
            return Ok(address);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    Ok(want.to_owned())
}

fn browser_command(url: &str) -> std::process::Command {
    let (program, leading): (&str, &[&str]) = if cfg!(windows) {
        ("rundll32.exe", &["url.dll,FileProtocolHandler"])
    } else if cfg!(target_os = "macos") {
        ("open", &[])
    } else {
        ("xdg-open", &[])
    };
    let mut command = std::process::Command::new(program);
    command.args(leading).arg(url);
    command
}

fn open_browser(url: &str) {
    let spawned = browser_command(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    if spawned.is_err() {
        eprintln!("could not open a browser; open the URL above yourself");
    }
}

pub async fn run(args: WebArgs) -> Result<(), String> {
    let control = Control::user();
    if matches!(args.command, Some(WebCommand::Status)) {
        return status(&control, args.addr).await;
    }
    let want = args.tcp.clone().or_else(|| args.addr.clone()).unwrap_or_else(|| DEFAULT_ADDR.to_owned());
    let address = match ensure_listener(&control, &want).await {
        Ok(address) => address,
        Err(err) => {
            eprintln!(
                "warning: the daemon is not running ({err})\nstart it with `jack-ketch daemon start --tcp {want}`, then reload the page."
            );
            want.clone()
        }
    };
    let shown = args.addr.unwrap_or(address);
    let token = read_or_create_token(&control.paths().token_file())?;
    let url = format!("http://{shown}/#token={token}");
    println!("{url}");
    println!("Remote: ssh -L 7350:127.0.0.1:7350 <host>, then open the URL above.");
    if !args.no_open {
        open_browser(&url);
    }
    Ok(())
}

async fn status(control: &Control, addr: Option<String>) -> Result<(), String> {
    let address = addr.or_else(|| tcp_addr_file(control));
    let alive = control.is_running().await;
    let token_path = control.paths().token_file();
    let token = std::fs::read_to_string(&token_path).is_ok_and(|t| !t.trim().is_empty());
    let tcp = match &address {
        Some(address) => reachable(address, Duration::from_secs(2)).await,
        None => false,
    };
    println!("daemon socket: {} alive={alive}", control.socket().display());
    println!("tcp listener: {} reachable={tcp}", address.as_deref().unwrap_or("(none)"));
    println!("token: {} present={token}", token_path.display());
    if tcp { Ok(()) } else { Err("web UI not reachable (run `jack-ketch web` to start it)".into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_gets_the_whole_url_as_one_argument() {
        let url = "http://127.0.0.1:7350/#token=a+b/c=";
        let command = browser_command(url);
        let args: Vec<_> = command.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        let program = command.get_program().to_string_lossy().into_owned();
        if cfg!(windows) {
            assert_eq!((program.as_str(), args), ("rundll32.exe", vec!["url.dll,FileProtocolHandler".to_owned(), url.to_owned()]));
        } else if cfg!(target_os = "macos") {
            assert_eq!((program.as_str(), args), ("open", vec![url.to_owned()]));
        } else {
            assert_eq!((program.as_str(), args), ("xdg-open", vec![url.to_owned()]));
        }
    }
}
