mod daemon;
mod doctor;
mod integrate;
mod web;

use std::process::ExitCode;

use clap::{Parser, Subcommand};

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Parser)]
#[command(name = "jack-ketch", version = VERSION, about = "Local process supervisor for AI coding agents", disable_help_subcommand = true)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    #[command(about = "Open the web UI (token URL + browser)")]
    Web(web::WebArgs),
    #[command(about = "Run the MCP server over stdio")]
    Serve(ServeArgs),
    #[command(about = "Manage the daemon that owns managed processes")]
    Daemon(daemon::DaemonArgs),
    #[command(about = "Inspect and install the jack-ketch MCP entry in agent harnesses")]
    Integrate(integrate::IntegrateArgs),
    #[command(about = "Check the daemon, its files and the harness integrations")]
    Doctor(doctor::DoctorArgs),
    #[command(about = "Print the version")]
    Version,
}

#[derive(clap::Args)]
struct ServeArgs {
    #[arg(long, help = "workspace path or id to serve (default: current project)")]
    project: Option<String>,
    #[arg(long, help = "harness id this client identifies as")]
    harness: Option<String>,
    #[arg(long = "max-wait-ms", default_value_t = 0, help = "cap for the wait tools in milliseconds (0 = per-harness limit)")]
    max_wait_ms: u64,
    #[arg(long, default_value = "", help = "tool set to expose: full or core")]
    toolset: String,
    #[arg(long, help = "verify daemon connectivity and the tool list, print one JSON line, exit")]
    check: bool,
}

fn env_or(value: Option<String>, key: &str) -> Option<String> {
    value.filter(|v| !v.is_empty()).or_else(|| std::env::var(key).ok().filter(|v| !v.is_empty()))
}

fn serve_options(args: ServeArgs) -> jk_mcp::Options {
    let max_wait_ms = if args.max_wait_ms > 0 {
        args.max_wait_ms
    } else {
        std::env::var("JACK_KETCH_MAX_WAIT_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(0)
    };
    jk_mcp::Options {
        workspace: env_or(args.project, "JACK_KETCH_PROJECT_ARG"),
        harness: args.harness.filter(|h| !h.is_empty()),
        max_wait_ms,
        toolset: env_or(Some(args.toolset), "JACK_KETCH_TOOLSET").unwrap_or_default(),
        socket: None,
        version: VERSION.into(),
    }
}

async fn serve_check(options: jk_mcp::Options) -> Result<(), String> {
    let mut out = serde_json::json!({"version": VERSION, "harness": options.harness.clone().unwrap_or_default()});
    let result = check(&options, &mut out).await;
    if let Err(err) = &result {
        out["ok"] = false.into();
        out["error"] = err.clone().into();
    }
    println!("{out}");
    result
}

async fn check(options: &jk_mcp::Options, out: &mut serde_json::Value) -> Result<(), String> {
    let (handler, opened) = jk_mcp::handler(options);
    handler.tools().await?;
    if let Some(bridge) = opened.get() {
        if let Ok(version) = bridge.call("SystemService/GetVersion", serde_json::json!({})).await {
            out["daemonVersion"] = version["daemonVersion"].clone();
        }
        out["workspace"] = bridge.scope().map(|s| s.path).unwrap_or_default().into();
        bridge.close().await;
    }
    let core = options.toolset.trim().eq_ignore_ascii_case("core");
    out["ok"] = true.into();
    out["tools"] = jk_mcp::exposed_count(core).into();
    Ok(())
}

async fn run(command: Command) -> Result<(), String> {
    match command {
        Command::Version => {
            println!("jack-ketch {VERSION}");
            Ok(())
        }
        Command::Serve(args) => {
            let check = args.check;
            let options = serve_options(args);
            if check { serve_check(options).await } else { jk_mcp::serve_stdio(options).await }
        }
        Command::Daemon(args) => daemon::run(args).await,
        Command::Web(args) => web::run(args).await,
        Command::Integrate(args) => tokio::task::spawn_blocking(move || integrate::run(args)).await.map_err(|err| err.to_string())?,
        Command::Doctor(args) => doctor::run(args).await,
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let Some(command) = cli.command else {
        let _ = <Cli as clap::CommandFactory>::command().print_help();
        println!();
        return ExitCode::SUCCESS;
    };
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_env("JACK_KETCH_LOG").unwrap_or_else(|_| "warn".into()))
        .init();
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("jack-ketch: {err}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run(command)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("jack-ketch: {err}");
            ExitCode::FAILURE
        }
    }
}
