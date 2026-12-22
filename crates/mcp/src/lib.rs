mod bridge;
mod limits;
mod server;
mod session;
mod surface;
mod tools;
mod verify;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use jk_link::Control;
use rmcp::ServiceExt;
use tokio::sync::OnceCell;

pub use bridge::{Bridge, default_workspace_path};
pub use limits::{harness_from_client, harness_from_env, wait_limit};
pub use server::JackKetch;
pub use session::Call;
pub use surface::{conform, surface, validate};
pub use tools::{Outcome, Tools};

#[derive(Clone, Debug, Default)]
pub struct Options {
    pub workspace: Option<String>,
    pub harness: Option<String>,
    pub max_wait_ms: u64,
    pub toolset: String,
    pub socket: Option<PathBuf>,
    pub version: String,
}

pub fn handler(options: &Options) -> (JackKetch, Arc<OnceCell<Arc<Bridge>>>) {
    let explicit = options.harness.as_ref().is_some_and(|h| !h.is_empty());
    let harness =
        options.harness.clone().filter(|h| !h.is_empty()).or_else(|| std::env::var("JACK_KETCH_HARNESS").ok().filter(|h| !h.is_empty()));
    let limits = Arc::new(limits::Limits::new(harness, explicit, options.max_wait_ms));
    let control = options.socket.clone().map_or_else(Control::user, |socket| Control::user().with_socket(socket));
    let opened: Arc<OnceCell<Arc<Bridge>>> = Arc::default();
    let workspace = options.workspace.clone();
    let agent = format!("mcp/{}", options.version);
    let harness = limits.harness();
    let slot = Arc::clone(&opened);
    let connect: server::Connect = Box::pin(async move {
        let bridge = Bridge::connect(control, workspace, harness, &agent).await?;
        let _ = slot.set(Arc::clone(&bridge));
        Ok(bridge)
    });
    let inner = server::Inner {
        limits,
        core: options.toolset.trim().eq_ignore_ascii_case("core"),
        version: options.version.clone(),
        progress_every: Duration::from_secs(5),
        tools: OnceCell::new(),
        connect: std::sync::Mutex::new(Some(connect)),
        seen: AtomicBool::new(false),
    };
    (JackKetch(Arc::new(inner)), opened)
}

pub async fn serve_stdio(options: Options) -> Result<(), String> {
    let (handler, opened) = handler(&options);
    let warm = handler.clone();
    tokio::spawn(async move {
        if let Err(err) = warm.tools().await {
            tracing::warn!(%err, "jack-ketch daemon connection failed");
        }
    });
    let service = handler.serve(rmcp::transport::stdio()).await.map_err(|err| err.to_string())?;
    let outcome = service.waiting().await.map(|_| ()).map_err(|err| err.to_string());
    if let Some(bridge) = opened.get() {
        bridge.close().await;
    }
    outcome
}

pub fn exposed_count(core: bool) -> usize {
    surface::exposed(core).count()
}
