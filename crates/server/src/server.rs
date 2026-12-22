use std::collections::HashSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use http::{HeaderValue, Method, Request, Response, StatusCode, header};
use http_body_util::{BodyExt, Limited};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use jk_engine::Engine;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::watch;

use crate::http::{ApiError, ApiResult, Body, Ctx, error_response, full, json_response, plain_error};
use crate::realtime::Hub;

const MAX_BODY: usize = 4 << 20;
const UNARY_DEADLINE: Duration = Duration::from_secs(30);
const LONG_POLL_DEADLINE: Duration = Duration::from_secs(11 * 60);
const RATE_PER_SECOND: f64 = 50.0;
const RATE_BURST: f64 = 200.0;
const WEB_CSP: &str = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; connect-src 'self'; style-src 'self' 'unsafe-inline'; worker-src 'self' blob:; img-src 'self' data:; font-src 'self' data:";

static AUDITED: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    HashSet::from([
        "ProcessService/Start",
        "ProcessService/Stop",
        "ProcessService/Restart",
        "ProcessService/Signal",
        "ProcessService/SendStdin",
        "ProcessService/Remove",
        "ProcessService/SetRestartPolicy",
        "ProcessService/OpenShell",
        "SystemService/KillPortHolder",
        "LogService/ClearLogs",
        "ConfigService/Apply",
        "IntegrationService/InstallMCP",
        "IntegrationService/RemoveMCP",
        "ConfigService/Rollback",
        "ConfigService/ResolveProposal",
        "ConfigService/SaveRun",
        "ConfigService/UpdateGitignore",
        "ProcessService/Probe",
        "ProcessService/RunChecks",
        "ProjectService/UpdateProject",
        "ProjectService/LinkWorkspace",
        "ProjectService/ForgetProject",
        "ProjectService/GC",
        "ProjectService/MergeNestedProject",
        "SystemService/UpdateSettings",
        "SystemService/Shutdown",
        "SystemService/EnableTCP",
        "SessionService/Close",
        "CredentialService/Upsert",
        "CredentialService/Delete",
        "CredentialService/Reveal",
        "CredentialService/ClearJar",
        "CredentialService/Refresh",
        "CredentialService/StartProxy",
        "CredentialService/StopProxy",
        "CredentialService/SetKeystore",
        "CredentialService/ResetKey",
    ])
});

const LONG_POLL: [&str; 3] = ["LogService/WaitForLog", "ProcessService/WaitForExit", "IntegrationService/Verify"];

#[derive(Clone, Debug, Default)]
pub struct ServerOptions {
    pub socket_path: PathBuf,
    pub token_path: PathBuf,
    pub tcp_addr_path: PathBuf,
    pub version: String,
    pub webui_dir: Option<PathBuf>,
}

struct Bucket {
    tokens: f64,
    at: Instant,
}

pub struct Server {
    pub(crate) engine: Engine,
    pub(crate) options: ServerOptions,
    pub(crate) started: Instant,
    pub(crate) hub: Hub,
    pub(crate) streams: AtomicI64,
    tcp_addr: Mutex<String>,
    bucket: Mutex<Bucket>,
    shutdown: watch::Sender<bool>,
}

pub fn ensure_token(path: &Path) -> std::io::Result<String> {
    if let Ok(text) = std::fs::read_to_string(path)
        && !text.trim().is_empty()
    {
        return Ok(text.trim().to_owned());
    }
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(std::io::Error::other)?;
    let token = hex::encode(bytes);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    write_private(path, &format!("{token}\n"))?;
    Ok(token)
}

fn write_private(path: &Path, contents: &str) -> std::io::Result<()> {
    std::fs::write(path, contents)?;
    #[cfg(unix)]
    std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    Ok(())
}

fn loopback_host(host: &str) -> bool {
    let name = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or(rest)
    } else {
        host.rsplit_once(':').map_or(host, |(h, _)| h)
    };
    matches!(name, "127.0.0.1" | "localhost" | "::1")
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or_default() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "wasm" => "application/wasm",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

impl Server {
    pub fn new(engine: Engine, options: ServerOptions) -> Arc<Self> {
        Arc::new(Self {
            engine,
            options,
            started: Instant::now(),
            hub: Hub::default(),
            streams: AtomicI64::new(0),
            tcp_addr: Mutex::new(String::new()),
            bucket: Mutex::new(Bucket { tokens: RATE_BURST, at: Instant::now() }),
            shutdown: watch::Sender::new(false),
        })
    }

    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    pub fn shutdown_requested(&self) -> watch::Receiver<bool> {
        self.shutdown.subscribe()
    }

    pub(crate) fn request_shutdown(&self) {
        let _ = self.shutdown.send(true);
    }

    pub fn tcp_addr(&self) -> String {
        self.tcp_addr.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    pub fn socket_path(&self) -> &Path {
        &self.options.socket_path
    }

    fn allow(&self) -> bool {
        let mut bucket = self.bucket.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = Instant::now();
        bucket.tokens = (bucket.tokens + now.duration_since(bucket.at).as_secs_f64() * RATE_PER_SECOND).min(RATE_BURST);
        bucket.at = now;
        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    pub fn bind_local(&self) -> std::io::Result<jk_ipc::Listener> {
        jk_ipc::Listener::bind(&self.options.socket_path)
    }

    pub async fn serve_local(self: &Arc<Self>, mut listener: jk_ipc::Listener) -> std::io::Result<()> {
        let mut shutdown = self.shutdown.subscribe();
        loop {
            let accepted = tokio::select! {
                _ = shutdown.changed() => return Ok(()),
                accepted = listener.accept() => accepted,
            };
            let Ok(stream) = accepted else {
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            };
            let server = Arc::clone(self);
            tokio::spawn(async move {
                let service = service_fn(move |request| {
                    let server = Arc::clone(&server);
                    async move { Ok::<_, std::convert::Infallible>(server.handle(request, None).await) }
                });
                let _ = http1::Builder::new()
                    .timer(TokioTimer::new())
                    .header_read_timeout(Duration::from_secs(5))
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    }

    pub fn serve_tcp(self: &Arc<Self>, address: &str) -> std::io::Result<String> {
        let current = self.tcp_addr();
        if !current.is_empty() {
            return Ok(current);
        }
        let token: Arc<str> = Arc::from(ensure_token(&self.options.token_path)?);
        let listener = std::net::TcpListener::bind(address)?;
        listener.set_nonblocking(true)?;
        let listener = TcpListener::from_std(listener)?;
        let bound = listener.local_addr()?.to_string();
        *self.tcp_addr.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = bound.clone();
        if !self.options.tcp_addr_path.as_os_str().is_empty() {
            if let Some(parent) = self.options.tcp_addr_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = write_private(&self.options.tcp_addr_path, &format!("{bound}\n"));
        }
        let server = Arc::clone(self);
        let mut shutdown = self.shutdown.subscribe();
        tokio::spawn(async move {
            loop {
                let accepted = tokio::select! {
                    _ = shutdown.changed() => return,
                    accepted = listener.accept() => accepted,
                };
                let Ok((stream, _)) = accepted else { continue };
                let server = Arc::clone(&server);
                let token = Arc::clone(&token);
                tokio::spawn(async move {
                    let service = service_fn(move |request| {
                        let server = Arc::clone(&server);
                        let token = Arc::clone(&token);
                        async move { Ok::<_, std::convert::Infallible>(server.handle(request, Some(token)).await) }
                    });
                    let _ = http1::Builder::new()
                        .timer(TokioTimer::new())
                        .header_read_timeout(Duration::from_secs(5))
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
            }
        });
        Ok(bound)
    }

    pub fn remove_tcp_addr_file(&self) {
        if !self.options.tcp_addr_path.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.options.tcp_addr_path);
        }
    }

    async fn handle(self: Arc<Self>, request: Request<Incoming>, token: Option<Arc<str>>) -> Response<Body> {
        let path = request.uri().path().to_owned();
        let Some(token) = token else { return self.api(request, &path, false).await };
        if path.starts_with("/api/") && !self.allow() {
            return plain_error(StatusCode::TOO_MANY_REQUESTS, "rate limited");
        }
        let host = request.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or_default();
        if !loopback_host(host) {
            return plain_error(StatusCode::FORBIDDEN, "forbidden host");
        }
        let Some(api_path) = path.strip_prefix("/api") else { return self.static_file(&path).await };
        if let Some(origin) = request.headers().get(header::ORIGIN).and_then(|o| o.to_str().ok())
            && !["http://127.0.0.1:", "http://localhost:", "http://[::1]:"].iter().any(|prefix| origin.starts_with(prefix))
        {
            return plain_error(StatusCode::FORBIDDEN, "forbidden origin");
        }
        let presented = request.headers().get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).unwrap_or_default();
        let presented = presented.strip_prefix("Bearer ").unwrap_or(presented);
        if !constant_time_eq(presented.as_bytes(), token.as_bytes()) {
            let mut response = plain_error(StatusCode::UNAUTHORIZED, "unauthorized");
            response.headers_mut().insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer realm=\"jack-ketch\""));
            return response;
        }
        let api_path = api_path.to_owned();
        self.api(request, &api_path, true).await
    }

    async fn static_file(&self, path: &str) -> Response<Body> {
        let Some(root) = &self.options.webui_dir else {
            return plain_error(StatusCode::NOT_FOUND, "the web UI is not bundled with this build");
        };
        let relative = path.trim_start_matches('/');
        let relative = if relative.is_empty() { "index.html" } else { relative };
        let safe = !relative.split('/').any(|part| part == ".." || part.is_empty());
        let candidate = root.join(relative);
        let (file, cache) = if safe && candidate.is_file() {
            let cache = if relative.starts_with("assets/") { "public, max-age=31536000, immutable" } else { "no-cache" };
            (candidate, cache)
        } else {
            (root.join("index.html"), "no-cache")
        };
        match tokio::fs::read(&file).await {
            Ok(bytes) => {
                let mut response = Response::new(full(bytes));
                let headers = response.headers_mut();
                headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type(&file)));
                headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
                headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(WEB_CSP));
                response
            }
            Err(_) => plain_error(StatusCode::NOT_FOUND, "not found"),
        }
    }

    async fn api(self: Arc<Self>, request: Request<Incoming>, path: &str, via_web: bool) -> Response<Body> {
        let Some(method) = path.strip_prefix("/jackketch.v1.").map(str::to_owned) else {
            return plain_error(StatusCode::NOT_FOUND, "not found");
        };
        if request.method() != Method::POST {
            return plain_error(StatusCode::METHOD_NOT_ALLOWED, "use POST");
        }
        let ctx = Arc::new(Ctx::new(&method, request.headers(), via_web));
        let body = match Limited::new(request.into_body(), MAX_BODY).collect().await {
            Ok(collected) => collected.to_bytes(),
            Err(_) => return error_response(&ApiError::invalid("request body too large or unreadable")),
        };
        let body: Value = if body.is_empty() { Value::Null } else { serde_json::from_slice(&body).unwrap_or(Value::Null) };
        crate::routes::dispatch(self, ctx, &method, body).await
    }

    pub(crate) async fn unary(&self, ctx: &Ctx, call: impl Future<Output = ApiResult>) -> Response<Body> {
        let started = Instant::now();
        let deadline = if LONG_POLL.contains(&ctx.method.as_str()) { LONG_POLL_DEADLINE } else { UNARY_DEADLINE };
        let result = match tokio::time::timeout(deadline, call).await {
            Ok(result) => result,
            Err(_) => Err(ApiError::new("context deadline exceeded")),
        };
        let elapsed = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
        let audited = AUDITED.contains(ctx.method.as_str());
        match result {
            Ok(value) => {
                if audited {
                    self.audit(ctx, "ok", elapsed);
                }
                json_response(StatusCode::OK, &value)
            }
            Err(err) => {
                if audited || err.code() == "policy_denied" {
                    self.audit(ctx, &format!("error:{}", err.code()), elapsed);
                }
                error_response(&err)
            }
        }
    }

    fn audit(&self, ctx: &Ctx, result: &str, duration_ms: i64) {
        let mut harness = ctx.harness.clone();
        if harness.is_empty()
            && !ctx.session.is_empty()
            && let Some(session) = self.engine.sessions().get(&ctx.session)
        {
            harness = session.harness;
        }
        let (workspace, project, args) = ctx.scope();
        let some = |text: &str| Some(text.to_owned()).filter(|t| !t.is_empty());
        let (session, harness, project, workspace, args) =
            (some(&ctx.session), some(&harness), some(&project), some(&workspace), some(&args));
        let _ = self.engine.store().append_audit(&jk_store::NewAudit {
            session_id: session.as_deref(),
            harness: harness.as_deref(),
            project_id: project.as_deref(),
            workspace_id: workspace.as_deref(),
            action: &ctx.method,
            args: args.as_deref(),
            result,
            duration_ms,
        });
    }

    pub(crate) fn stream_counts(&self) -> Value {
        let n = self.streams.load(Ordering::Relaxed);
        json!({"total": n, "byRoute": {"RealtimeService/Connect": n}})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_and_tokens() {
        assert!(loopback_host("127.0.0.1:7350") && loopback_host("localhost") && loopback_host("[::1]:80"));
        assert!(!loopback_host("evil.example:7350") && !loopback_host("10.0.0.1:1"));
        assert!(constant_time_eq(b"abc", b"abc") && !constant_time_eq(b"abc", b"abd") && !constant_time_eq(b"a", b"ab"));
        assert_eq!(content_type(Path::new("x/app.js")), "text/javascript; charset=utf-8");
    }
}
