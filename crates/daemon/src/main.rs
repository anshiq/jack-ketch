use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use jk_engine::{Engine, EngineOptions};
use jk_server::{Server, ServerOptions};
use jk_store::Store;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const IDLE_CHECK: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Args {
    socket: Option<PathBuf>,
    data: Option<PathBuf>,
    runtime: Option<PathBuf>,
    tcp: Option<String>,
    token_file: Option<PathBuf>,
    webui: Option<PathBuf>,
    version: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args::default();
    let mut items = std::env::args().skip(1);
    while let Some(arg) = items.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) => (flag.to_owned(), Some(value.to_owned())),
            None => (arg.clone(), None),
        };
        let mut value = || inline.clone().or_else(|| items.next()).ok_or_else(|| format!("{flag} needs a value"));
        match flag.trim_start_matches('-') {
            "version" => args.version = true,
            "foreground" => {}
            "socket" => args.socket = Some(value()?.into()),
            "data" => args.data = Some(value()?.into()),
            "runtime" => args.runtime = Some(value()?.into()),
            "tcp" => args.tcp = Some(value()?),
            "token-file" => args.token_file = Some(value()?.into()),
            "webui" => args.webui = Some(value()?.into()),
            other => return Err(format!("unknown flag {other:?} (flags: --socket --data --runtime --tcp --token-file --webui --version)")),
        }
    }
    Ok(args)
}

fn lock(path: &std::path::Path) -> Result<std::fs::File, String> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .map_err(|err| format!("lock {}: {err}", path.display()))?;
    file.try_lock().map_err(|_| format!("another jackketchd is already running ({})", path.display()))?;
    Ok(file)
}

async fn wait_for_stop(server: &Arc<Server>, engine: &Engine) {
    let mut requested = server.shutdown_requested();
    let mut terminate = termination();
    let mut idle = tokio::time::interval(IDLE_CHECK);
    idle.tick().await;
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => return,
            _ = requested.changed() => return,
            () = terminate.as_mut() => return,
            _ = idle.tick() => {
                if engine.idle_exit().is_some_and(|after| engine.idle_longer_than(after)) {
                    tracing::info!("idle exit");
                    return;
                }
            }
        }
    }
}

#[cfg(unix)]
fn termination() -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut terminate = signal(SignalKind::terminate()).ok();
    Box::pin(async move {
        match terminate.as_mut() {
            Some(signal) => {
                signal.recv().await;
            }
            None => std::future::pending().await,
        }
    })
}

#[cfg(windows)]
fn termination() -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
    use tokio::signal::windows::{ctrl_break, ctrl_close, ctrl_shutdown};
    let (mut brk, mut close, mut shutdown) = (ctrl_break().ok(), ctrl_close().ok(), ctrl_shutdown().ok());
    Box::pin(async move {
        tokio::select! {
            () = async { match brk.as_mut() { Some(s) => { s.recv().await; } None => std::future::pending().await } } => {}
            () = async { match close.as_mut() { Some(s) => { s.recv().await; } None => std::future::pending().await } } => {}
            () = async { match shutdown.as_mut() { Some(s) => { s.recv().await; } None => std::future::pending().await } } => {}
        }
    })
}

fn private_dir(dir: &std::path::Path) {
    #[cfg(unix)]
    let _ = std::fs::set_permissions(dir, <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700));
    #[cfg(not(unix))]
    let _ = dir;
}

fn bundled_webui() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    [dir.join("web"), dir.join("../share/jack-ketch/web"), dir.join("../web-dist")]
        .into_iter()
        .find(|candidate| candidate.join("index.html").is_file())
}

async fn run(args: Args) -> Result<(), String> {
    let paths = jk_paths::Paths::user();
    let runtime = args.runtime.clone().unwrap_or_else(|| paths.runtime.clone());
    let data = args.data.clone().unwrap_or_else(|| paths.data.clone());
    for dir in [&runtime, &data, &paths.config, &paths.state] {
        std::fs::create_dir_all(dir).map_err(|err| format!("create {}: {err}", dir.display()))?;
        private_dir(dir);
    }
    let _lock = lock(&runtime.join("jackketchd.lock"))?;
    let pid_file = runtime.join("jackketchd.pid");
    std::fs::write(&pid_file, format!("{}\n", std::process::id())).map_err(|err| format!("write pid: {err}"))?;
    let store = Arc::new(Store::open(data.join("state.db")).map_err(|err| format!("open state.db: {err}"))?);
    let engine = Engine::new(Arc::clone(&store), EngineOptions { data_dir: data.clone(), version: VERSION.into(), keys: None });
    let (converted, failures) = engine.convert_stored_configs();
    if converted > 0 {
        tracing::info!(converted, "converted stored YAML configs to TOML");
    }
    for failure in failures {
        tracing::warn!(%failure, "config conversion failed");
    }
    let instances = engine.close_stale_instances();
    let sessions = engine.close_stale_sessions();
    if instances + sessions > 0 {
        tracing::info!(instances, sessions, "closed state left by the previous daemon");
    }
    let options = ServerOptions {
        socket_path: args.socket.clone().unwrap_or_else(|| jk_paths::socket_in(&runtime)),
        token_path: args.token_file.clone().unwrap_or_else(|| paths.token_file()),
        tcp_addr_path: runtime.join("tcp.addr"),
        version: VERSION.into(),
        webui_dir: args
            .webui
            .clone()
            .or_else(|| std::env::var_os("JACKKETCHD_WEBUI").filter(|v| !v.is_empty()).map(PathBuf::from))
            .or_else(bundled_webui),
    };
    let server = Server::new(engine.clone(), options);
    let local = server.bind_local().map_err(|err| format!("listen on {}: {err}", server.socket_path().display()))?;
    let serving = Arc::clone(&server);
    let listener = tokio::spawn(async move { serving.serve_local(local).await });
    if let Some(address) = &args.tcp {
        let bound = server.serve_tcp(address).map_err(|err| format!("tcp {address}: {err}"))?;
        tracing::info!(addr = %bound, "tcp listener");
    }
    tracing::info!(socket = %server.socket_path().display(), version = VERSION, "jackketchd ready");
    wait_for_stop(&server, &engine).await;
    tracing::info!("shutting down; stopping managed processes");
    listener.abort();
    engine.close().await;
    server.remove_tcp_addr_file();
    let _ = std::fs::remove_file(server.socket_path());
    let _ = std::fs::remove_file(&pid_file);
    Ok(())
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(args) => args,
        Err(err) => {
            eprintln!("jackketchd: {err}");
            return ExitCode::from(2);
        }
    };
    if args.version {
        println!("{VERSION}");
        return ExitCode::SUCCESS;
    }
    tracing_subscriber::fmt()
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_writer(std::io::stderr)
        .init();
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("jackketchd: {err}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run(args)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("jackketchd: {err}");
            ExitCode::FAILURE
        }
    }
}
