use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderMap, Request, Response, StatusCode, header};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use jk_credentials::{Escape, KeySource, ProxyManager, STATUS_EMPTY, STATUS_OK, Service, client};
use jk_proto::api::{CredentialExtract, CredentialField, CredentialRecipe, UpsertCredentialRequest};
use jk_secrets::Key;
use jk_store::Store;
use url::Url;

struct Fixture {
    service: Arc<Service>,
    project: String,
}

fn fixture() -> Fixture {
    let store = Arc::new(Store::open_in_memory().expect("store"));
    let project = store.create_project("shop").expect("project").id;
    let keys: Arc<dyn KeySource> = Arc::new(Key::from_bytes([7; 32]));
    Fixture { service: Service::new(store, keys), project }
}

fn field(name: &str, kind: &str, target: &str, value: &str) -> CredentialField {
    CredentialField { name: name.into(), kind: kind.into(), target: target.into(), value: value.into(), ..CredentialField::default() }
}

fn profile(name: &str, fields: Vec<CredentialField>) -> UpsertCredentialRequest {
    UpsertCredentialRequest { name: name.into(), fields, ..UpsertCredentialRequest::default() }
}

#[tokio::test]
async fn profiles_are_sealed_validated_and_viewed_without_secrets() {
    let f = fixture();
    let saved = f
        .service
        .upsert(
            &f.project,
            UpsertCredentialRequest {
                default: true,
                ..profile("dev", vec![field("token", "bearer", "", "tok-123456"), field("tenant", "header", "X-Tenant", "acme")])
            },
        )
        .await
        .expect("upsert");
    assert_eq!(saved.status, STATUS_OK);
    assert!(saved.fields[0].secret && saved.fields[0].value.is_empty() && saved.fields[0].has_value);
    assert_eq!((saved.fields[1].secret, saved.fields[1].value.as_str()), (false, "acme"));
    let row = f.service.get(&f.project, "dev").expect("get").row;
    assert!(row.fields_json.contains("enc:v1:") && !row.fields_json.contains("tok-123456"), "{}", row.fields_json);
    assert_eq!(f.service.reveal(&f.project, &saved.id, "token").expect("reveal"), "tok-123456");
    let kept = f
        .service
        .upsert(
            &f.project,
            UpsertCredentialRequest {
                id: saved.id.clone(),
                ..profile("dev", vec![CredentialField { keep: true, ..field("token", "bearer", "", "") }])
            },
        )
        .await
        .expect("keep");
    assert_eq!(kept.fields.len(), 1);
    assert_eq!(f.service.reveal(&f.project, &saved.id, "token").expect("kept"), "tok-123456");
    for (bad, message) in [
        (profile("bad name", vec![]), "profile name must be"),
        (profile("x", vec![field("h", "header", "bad header", "v")]), "needs a valid header name"),
        (profile("x", vec![field("q", "query", "", "v")]), "needs a query name as its target"),
        (profile("x", vec![field("a", "magic", "", "v")]), "unknown kind \"magic\""),
        (profile("x", vec![field("a", "bearer", "", "1"), field("A", "bearer", "", "2")]), "duplicate field"),
    ] {
        let err = f.service.upsert(&f.project, bad).await.expect_err("invalid").to_string();
        assert!(err.contains(message), "{err}");
    }
    let clash = f.service.upsert(&f.project, profile("dev", vec![])).await.expect_err("clash");
    assert!(clash.to_string().contains("already exists"), "{clash}");
    let empty = f.service.upsert(&f.project, profile("ci", vec![field("api_key", "header", "X-Key", "")])).await.expect("empty");
    assert_eq!(empty.status, STATUS_EMPTY);
    assert_eq!(f.service.list(&f.project).expect("list").len(), 2);
    let scrubber = f.service.project_scrubber(&f.project);
    assert_eq!(scrubber.scrub("Authorization: Bearer tok-123456"), "Authorization: Bearer [credential:dev.token]");
    f.service.delete(&f.project, &empty.id).expect("delete");
    assert!(f.service.delete(&f.project, &empty.id).is_err());
    assert_eq!(f.service.reset_secrets().expect("reset"), 1);
    assert_eq!(f.service.reveal(&f.project, &saved.id, "token").expect("cleared"), "");
}

#[tokio::test]
async fn resolution_expansion_and_application() {
    let f = fixture();
    let scope = f.service.scope(&f.project);
    assert!(scope.resolve("", "api").expect("no default").is_none());
    let missing = scope.resolve("ghost", "api").err().expect("missing").to_string();
    assert!(missing.contains("this project has none"), "{missing}");
    f.service
        .upsert(
            &f.project,
            UpsertCredentialRequest {
                default: true,
                apps: vec!["api".into()],
                ..profile(
                    "dev",
                    vec![
                        field("token", "bearer", "", "tok 1/2"),
                        field("sid", "cookie", "session", "s3ssion"),
                        field("tenant", "query", "tenant", "acme"),
                        field("user", "variable", "", "ann@example.com"),
                    ],
                )
            },
        )
        .await
        .expect("upsert");
    assert!(scope.resolve("", "web").expect("other app").is_none());
    assert!(scope.resolve("dev", "web").is_err());
    assert!(scope.resolve("none", "api").expect("none").is_none());
    let active = scope.resolve("", "api").expect("resolve").expect("default");
    assert!(!active.explicit());
    assert_eq!(active.expand("/u/${cred:user}?t=${cred:token}", Escape::Url).expect("url"), "/u/ann%40example.com?t=tok+1%2F2");
    assert_eq!(active.expand("{\"u\":\"${cred:USER}\"}", Escape::Json).expect("json"), "{\"u\":\"ann@example.com\"}");
    assert!(active.expand("${cred:nope}", Escape::None).is_err());
    let mut url = Url::parse("http://127.0.0.1:3000/items?b=2&tenant=old").expect("url");
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, "theme=dark; session=stale".parse().expect("cookie"));
    active.apply(&mut url, &mut headers);
    assert_eq!(url.query(), Some("b=2&tenant=acme"));
    assert_eq!(headers[header::AUTHORIZATION], "Bearer tok 1/2");
    assert_eq!(headers[header::COOKIE], "theme=dark; session=s3ssion");
}

struct Upstream {
    url: Url,
    logins: Arc<AtomicUsize>,
}

async fn upstream_handler(request: Request<Incoming>, logins: Arc<AtomicUsize>) -> Response<Full<Bytes>> {
    let path = request.uri().path().to_owned();
    let auth = request.headers().get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
    let cookie = request.headers().get(header::COOKIE).and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
    let body = request.into_body().collect().await.map(|b| b.to_bytes()).unwrap_or_default();
    let reply = |status: StatusCode, body: String| {
        let mut response = Response::new(Full::new(Bytes::from(body)));
        *response.status_mut() = status;
        response.headers_mut().insert(header::CONTENT_TYPE, "application/json".parse().expect("ct"));
        response
    };
    match path.as_str() {
        "/auth/login" => {
            if !String::from_utf8_lossy(&body).contains("\"password\":\"hunter22\"") {
                return reply(StatusCode::UNAUTHORIZED, "{}".into());
            }
            let count = logins.fetch_add(1, Ordering::SeqCst) + 1;
            let mut response = reply(StatusCode::OK, format!("{{\"data\":{{\"token\":\"fresh-token-{count}\",\"expires_in\":3600}}}}"));
            response.headers_mut().insert(header::SET_COOKIE, "sid=cookie-value-1; Path=/; HttpOnly".parse().expect("set-cookie"));
            response
        }
        "/me" if auth.starts_with("Bearer fresh-token-") => {
            reply(StatusCode::OK, format!("{{\"echo\":\"{auth}\",\"cookie\":\"{cookie}\"}}"))
        }
        "/me" => reply(StatusCode::UNAUTHORIZED, "{\"error\":\"unauthorized\"}".into()),
        "/redirect" => {
            let mut response = reply(StatusCode::FOUND, String::new());
            response.headers_mut().insert(header::LOCATION, "http://upstream.invalid/next".parse().expect("loc"));
            response
        }
        _ => reply(StatusCode::NOT_FOUND, "{}".into()),
    }
}

async fn upstream() -> Upstream {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = Url::parse(&format!("http://{}", listener.local_addr().expect("addr"))).expect("url");
    let logins = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&logins);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let counter = Arc::clone(&counter);
            tokio::spawn(async move {
                let service = service_fn(move |request| {
                    let counter = Arc::clone(&counter);
                    async move { Ok::<_, Infallible>(upstream_handler(request, counter).await) }
                });
                let _ = http1::Builder::new().serve_connection(TokioIo::new(stream), service).await;
            });
        }
    });
    Upstream { url, logins }
}

fn login_profile() -> UpsertCredentialRequest {
    UpsertCredentialRequest {
        recipe: Some(CredentialRecipe {
            url: "/auth/login".into(),
            body: "{\"username\":\"${cred:username}\",\"password\":\"${cred:password}\"}".into(),
            extract: vec![CredentialExtract {
                source: "json".into(),
                path: "$.data.token".into(),
                field: "token".into(),
                expires_in_path: "data.expires_in".into(),
                ..CredentialExtract::default()
            }],
            ..CredentialRecipe::default()
        }),
        ..profile("login", vec![field("username", "variable", "", "ann"), field("password", "variable", "", "hunter22")])
    }
}

#[tokio::test]
async fn login_recipe_refreshes_tokens_and_captures_cookies() {
    let f = fixture();
    let server = upstream().await;
    let saved = f.service.upsert(&f.project, login_profile()).await.expect("upsert");
    assert_eq!(saved.status, STATUS_EMPTY);
    assert_eq!(saved.fields.iter().map(|f| (f.name.as_str(), f.secret)).collect::<Vec<_>>(), [("username", false), ("password", true)]);
    let scope = f.service.scope(&f.project);
    let mut active = scope.resolve_for("login").expect("resolve");
    assert!(active.needs_refresh());
    active.refresh(&server.url, &client()).await.expect("refresh");
    assert_eq!(server.logins.load(Ordering::SeqCst), 1);
    let refreshed = f.service.list(&f.project).expect("list").remove(0);
    assert_eq!(refreshed.status, STATUS_OK);
    assert!(refreshed.expires_at > jiff::Timestamp::now().as_second() + 3000);
    assert_eq!(refreshed.cookies.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["sid"]);
    assert!(refreshed.last_refresh_at > 0);
    assert_eq!(f.service.reveal(&f.project, &saved.id, "token").expect("token"), "fresh-token-1");
    assert_eq!(f.service.reveal(&f.project, &saved.id, "cookie:sid").expect("cookie"), "cookie-value-1");
    let mut again = scope.resolve_for("login").expect("resolve");
    again.refresh(&server.url, &client()).await.expect("second");
    assert_eq!(server.logins.load(Ordering::SeqCst), 2);
    assert_eq!(f.service.reveal(&f.project, &saved.id, "token").expect("token"), "fresh-token-2");
    let mut bad = UpsertCredentialRequest { id: saved.id.clone(), ..login_profile() };
    bad.fields[1].value = "wrong".into();
    f.service.upsert(&f.project, bad).await.expect("update");
    let mut failing = scope.resolve_for("login").expect("resolve");
    let err = failing.refresh(&server.url, &client()).await.expect_err("401");
    assert!(err.contains("HTTP 401"), "{err}");
    assert!(f.service.list(&f.project).expect("list")[0].last_error.contains("HTTP 401"));
}

#[tokio::test]
async fn proxy_injects_credentials_refreshes_and_scrubs() {
    let f = fixture();
    let server = upstream().await;
    f.service.upsert(&f.project, login_profile()).await.expect("upsert");
    let proxies = ProxyManager::new(Arc::clone(&f.service));
    let proxy = proxies.start(&f.project, "login", &server.url, Duration::from_secs(60), "e2e").await.expect("start");
    assert!(proxy.id.starts_with("px_") && proxy.id.len() == 15, "{}", proxy.id);
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).no_proxy().build().expect("client");
    let response = http.get(format!("{}/me", proxy.url)).send().await.expect("request");
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["x-jack-ketch-credential"], "login");
    let body = response.text().await.expect("body");
    assert_eq!(body, "{\"echo\":\"Bearer [credential:login.token]\",\"cookie\":\"sid=[credential:login.cookie.sid]\"}");
    let redirect = http.get(format!("{}/redirect", proxy.url)).send().await.expect("redirect");
    assert_eq!(redirect.status(), 302);
    let forbidden = http.get(format!("{}/me", proxy.url)).header(header::HOST, "evil.example").send().await.expect("forbidden");
    assert_eq!(forbidden.status(), 403);
    let listed = proxies.list(&f.project);
    assert_eq!((listed.len(), listed[0].requests, listed[0].refreshes, listed[0].last_status), (1, 2, 1, 302));
    assert!(proxies.stop("other", &proxy.id).is_err());
    proxies.stop(&f.project, &proxy.id).expect("stop");
    assert!(proxies.list("").is_empty());
    assert!(proxies.start(&f.project, "login", &Url::parse("ftp://x").expect("url"), Duration::ZERO, "").await.is_err());
}

#[tokio::test]
async fn go_profiles_under_another_key_list_as_unreadable() {
    let copy = std::env::temp_dir().join(format!("jk-credentials-go-{}.db", std::process::id()));
    std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/../store/tests/fixtures/go-state.db"), &copy).expect("copy fixture");
    let store = Arc::new(Store::open(&copy).expect("open"));
    let project = store
        .projects()
        .expect("projects")
        .into_iter()
        .find(|p| store.default_credential(&p.id).ok().flatten().is_some())
        .expect("project")
        .id;
    let bytes: [u8; 32] = std::array::from_fn(|i| u8::try_from(i).expect("byte"));
    let keys: Arc<dyn KeySource> = Arc::new(Key::from_bytes(bytes));
    let service = Service::new(store, keys);
    let profiles = service.list(&project).expect("list");
    let _ = std::fs::remove_file(&copy);
    assert_eq!(profiles.len(), 1);
    assert_eq!((profiles[0].name.as_str(), profiles[0].status.as_str(), profiles[0].default), ("staging", "unreadable", true));
    assert_eq!(profiles[0].last_error, "profile \"staging\" field \"token\": cannot decrypt: the credentials key does not match");
}
