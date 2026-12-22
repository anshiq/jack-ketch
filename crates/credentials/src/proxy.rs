use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt;
use http::{HeaderMap, HeaderValue, Request, Response, StatusCode, header};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full, Limited, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use jk_proto::api::CredentialProxy;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use url::Url;

use crate::active::Active;
use crate::recipe::{read_limited, set_cookies};
use crate::service::{CredentialError, Result, Service};

pub const DEFAULT_PROXY_TTL: Duration = Duration::from_secs(30 * 60);
pub const MAX_PROXY_TTL: Duration = Duration::from_secs(8 * 3600);
const MAX_REQUEST_BODY: usize = 8 << 20;
const MAX_SCRUB_BODY: usize = 16 << 20;
const HOP_HEADERS: [&str; 9] = [
    "connection",
    "proxy-connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

type Body = BoxBody<Bytes, std::io::Error>;

fn full(data: impl Into<Bytes>) -> Body {
    Full::new(data.into()).map_err(|never: Infallible| match never {}).boxed()
}

fn error(status: StatusCode, message: &str) -> Response<Body> {
    let mut response = Response::new(full(format!("{message}\n")));
    *response.status_mut() = status;
    response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
    response
}

fn textual(content_type: &str) -> bool {
    let lower = content_type.to_lowercase();
    lower.is_empty()
        || [
            "text/",
            "application/json",
            "application/xml",
            "application/javascript",
            "application/x-www-form-urlencoded",
            "application/xhtml",
            "+json",
            "+xml",
            "application/graphql",
        ]
        .iter()
        .any(|marker| lower.contains(marker))
}

struct Item {
    info: CredentialProxy,
    project_id: String,
    upstream: Url,
    port: u16,
    service: Arc<Service>,
    client: reqwest::Client,
    requests: AtomicU64,
    refreshes: AtomicU64,
    status: AtomicU32,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl Item {
    fn snapshot(&self) -> CredentialProxy {
        CredentialProxy {
            requests: self.requests.load(Ordering::Relaxed),
            refreshes: self.refreshes.load(Ordering::Relaxed),
            last_status: self.status.load(Ordering::Relaxed),
            ..self.info.clone()
        }
    }

    fn host_ok(&self, headers: &HeaderMap) -> bool {
        let Some(host) = headers.get(header::HOST).and_then(|h| h.to_str().ok()) else { return false };
        let Some((name, port)) = host.rsplit_once(':') else { return false };
        let name = name.trim_start_matches('[').trim_end_matches(']');
        ["127.0.0.1", "localhost", "::1"].contains(&name) && port.parse() == Ok(self.port)
    }

    fn stop(&self) {
        for task in self.tasks.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).drain(..) {
            task.abort();
        }
    }

    async fn handle(self: Arc<Self>, request: Request<Incoming>) -> Response<Body> {
        if !self.host_ok(request.headers()) {
            return error(StatusCode::FORBIDDEN, "forbidden host");
        }
        if request.headers().get("sec-fetch-site").is_some_and(|v| v == "cross-site") {
            return error(StatusCode::FORBIDDEN, "cross-site requests are not allowed through the credential proxy");
        }
        if request.headers().get(header::UPGRADE).and_then(|v| v.to_str().ok()).is_some_and(|v| v.eq_ignore_ascii_case("websocket")) {
            return error(StatusCode::NOT_IMPLEMENTED, "the credential proxy does not support WebSocket upgrades");
        }
        let (parts, body) = request.into_parts();
        let Ok(body) = Limited::new(body, MAX_REQUEST_BODY).collect().await.map(|collected| collected.to_bytes()) else {
            return error(StatusCode::PAYLOAD_TOO_LARGE, "request body too large");
        };
        self.requests.fetch_add(1, Ordering::Relaxed);
        let mut active = match self.service.scope(&self.project_id).resolve_for(&self.info.profile) {
            Ok(active) => active,
            Err(err) => return error(StatusCode::BAD_GATEWAY, &err.to_string()),
        };
        let mut target = self.upstream.clone();
        target.set_path(&format!("{}{}", self.upstream.path().trim_end_matches('/'), parts.uri.path()));
        target.set_query(parts.uri.query());
        if active.needs_refresh() && active.refresh(&self.upstream, &self.client).await.is_ok() {
            self.refreshes.fetch_add(1, Ordering::Relaxed);
        }
        let mut attempt = 0;
        let response = loop {
            let mut headers = parts.headers.clone();
            for name in HOP_HEADERS {
                headers.remove(name);
            }
            for name in [header::ORIGIN, header::REFERER, header::HOST, header::CONTENT_LENGTH] {
                headers.remove(name);
            }
            headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("identity"));
            let mut url = target.clone();
            active.apply(&mut url, &mut headers);
            let sent = self.client.request(parts.method.clone(), url).headers(headers).body(body.clone()).send().await;
            let response = match sent {
                Ok(response) => response,
                Err(err) => return error(StatusCode::BAD_GATEWAY, &active.scrubber().scrub(&format!("upstream request failed: {err}"))),
            };
            if response.status() == StatusCode::UNAUTHORIZED
                && attempt == 0
                && active.has_recipe()
                && active.refresh(&self.upstream, &self.client).await.is_ok()
            {
                self.refreshes.fetch_add(1, Ordering::Relaxed);
                attempt += 1;
                continue;
            }
            break response;
        };
        self.status.store(u32::from(response.status().as_u16()), Ordering::Relaxed);
        let cookies = set_cookies(response.headers());
        active.capture(&crate::active::hostname(&self.upstream), &cookies).await;
        self.relay(response, &active).await
    }

    async fn relay(&self, response: reqwest::Response, active: &Active) -> Response<Body> {
        let scrubber = active.scrubber();
        let status = response.status();
        let content_type = response.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
        let proxy_origin = format!("http://127.0.0.1:{}", self.port);
        let upstream_origin = self.upstream.origin().ascii_serialization();
        let mut headers = HeaderMap::new();
        for (name, value) in response.headers() {
            if name == header::SET_COOKIE || name == header::CONTENT_LENGTH || HOP_HEADERS.contains(&name.as_str()) {
                continue;
            }
            let mut text = scrubber.scrub(&String::from_utf8_lossy(value.as_bytes()));
            if name == header::LOCATION {
                text = text.replacen(&upstream_origin, &proxy_origin, 1);
            }
            if let Ok(value) = HeaderValue::try_from(text) {
                headers.append(name.clone(), value);
            }
        }
        if let Ok(value) = HeaderValue::try_from(active.name()) {
            headers.insert("x-jack-ketch-credential", value);
        }
        let streaming = content_type.to_lowercase().contains("text/event-stream");
        let body = if streaming || !textual(&content_type) || scrubber.is_empty() {
            if !streaming && let Some(length) = response.content_length() {
                headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
            }
            let scrub = streaming && !scrubber.is_empty();
            let stream = futures::stream::unfold((response, scrubber), move |(mut response, scrubber)| async move {
                match response.chunk().await {
                    Ok(Some(chunk)) => {
                        let chunk = if scrub { Bytes::from(scrubber.scrub(&String::from_utf8_lossy(&chunk))) } else { chunk };
                        Some((Ok(Frame::data(chunk)), (response, scrubber)))
                    }
                    Ok(None) => None,
                    Err(err) => Some((Err(std::io::Error::other(err)), (response, scrubber))),
                }
            });
            BodyExt::boxed(StreamBody::new(stream.fuse()))
        } else {
            let (data, too_large, _) = read_limited(response, MAX_SCRUB_BODY).await;
            if too_large {
                return error(
                    StatusCode::BAD_GATEWAY,
                    &format!("response is larger than {} MiB and cannot be scrubbed", MAX_SCRUB_BODY >> 20),
                );
            }
            let clean = scrubber.scrub(&String::from_utf8_lossy(&data));
            headers.insert(header::CONTENT_LENGTH, HeaderValue::from(clean.len()));
            full(clean)
        };
        let mut out = Response::new(body);
        *out.status_mut() = status;
        *out.headers_mut() = headers;
        out
    }
}

struct Inner {
    service: Arc<Service>,
    items: Mutex<HashMap<String, Arc<Item>>>,
}

#[derive(Clone)]
pub struct ProxyManager {
    inner: Arc<Inner>,
}

fn proxy_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(90))
        .read_timeout(Duration::from_secs(60))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .unwrap_or_default()
}

impl ProxyManager {
    pub fn new(service: Arc<Service>) -> Self {
        Self { inner: Arc::new(Inner { service, items: Mutex::new(HashMap::new()) }) }
    }

    fn items(&self) -> MutexGuard<'_, HashMap<String, Arc<Item>>> {
        self.inner.items.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub async fn start(&self, project_id: &str, profile: &str, upstream: &Url, ttl: Duration, label: &str) -> Result<CredentialProxy> {
        if upstream.host_str().is_none_or(str::is_empty) || !matches!(upstream.scheme(), "http" | "https") {
            return Err(CredentialError::Invalid("upstream must be an http(s) URL".into()));
        }
        let active = self.inner.service.scope(project_id).resolve_for(profile)?;
        let ttl = if ttl.is_zero() { DEFAULT_PROXY_TTL } else { ttl.min(MAX_PROXY_TTL) };
        let listener = TcpListener::bind("127.0.0.1:0").await.map_err(|err| CredentialError::Invalid(err.to_string()))?;
        let port = listener.local_addr().map_err(|err| CredentialError::Invalid(err.to_string()))?.port();
        let mut base = upstream.clone();
        let path = base.path().trim_end_matches('/').to_owned();
        base.set_path(&path);
        base.set_query(None);
        base.set_fragment(None);
        let now = jiff::Timestamp::now().as_second();
        let random = crate::service::new_id();
        let id = format!("px_{}", &random["cred_".len().."cred_".len() + 12]);
        let item = Arc::new(Item {
            info: CredentialProxy {
                id: id.clone(),
                profile: active.name().to_owned(),
                upstream: base.as_str().trim_end_matches('/').to_owned(),
                url: format!("http://127.0.0.1:{port}"),
                label: label.to_owned(),
                created_at: now,
                expires_at: now + i64::try_from(ttl.as_secs()).unwrap_or(i64::MAX),
                ..CredentialProxy::default()
            },
            project_id: project_id.to_owned(),
            upstream: base,
            port,
            service: Arc::clone(&self.inner.service),
            client: proxy_client(),
            requests: AtomicU64::new(0),
            refreshes: AtomicU64::new(0),
            status: AtomicU32::new(0),
            tasks: Mutex::new(Vec::new()),
        });
        let serving = Arc::downgrade(&item);
        let accept = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let Some(item) = serving.upgrade() else { return };
                tokio::spawn(async move {
                    let service = service_fn(move |request| {
                        let item = Arc::clone(&item);
                        async move { Ok::<_, Infallible>(item.handle(request).await) }
                    });
                    let _ = http1::Builder::new()
                        .timer(TokioTimer::new())
                        .header_read_timeout(Duration::from_secs(10))
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
            }
        });
        let weak: Weak<Inner> = Arc::downgrade(&self.inner);
        let expiring = id.clone();
        let expiry = tokio::spawn(async move {
            tokio::time::sleep(ttl).await;
            if let Some(inner) = weak.upgrade() {
                ProxyManager { inner }.remove(&expiring);
            }
        });
        item.tasks.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).extend([accept, expiry]);
        let snapshot = item.snapshot();
        self.items().insert(id, item);
        Ok(snapshot)
    }

    fn remove(&self, id: &str) -> bool {
        let item = self.items().remove(id);
        item.map(|item| item.stop()).is_some()
    }

    pub fn stop(&self, project_id: &str, id: &str) -> Result<()> {
        let owned = self.items().get(id).is_some_and(|item| item.project_id == project_id);
        if !owned || !self.remove(id) {
            return Err(CredentialError::Invalid("no such proxy".into()));
        }
        Ok(())
    }

    pub fn list(&self, project_id: &str) -> Vec<CredentialProxy> {
        let mut out: Vec<CredentialProxy> = self
            .items()
            .values()
            .filter(|item| project_id.is_empty() || item.project_id == project_id)
            .map(|item| item.snapshot())
            .collect();
        out.sort_by_key(|proxy| proxy.created_at);
        out
    }

    pub fn stop_all(&self) {
        let ids: Vec<String> = self.items().keys().cloned().collect();
        for id in ids {
            self.remove(&id);
        }
    }
}
