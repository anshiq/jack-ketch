#![cfg(unix)]

use std::path::PathBuf;
use std::sync::Arc;

use jk_config::parse;
use jk_credentials::{KeySource, Service};
use jk_proto::api::{CredentialField, ProbeRequest, RunChecksRequest, StartRequest, UpsertCredentialRequest, WaitForLogRequest};
use jk_runtime::{BaseEnv, Error, Loaded, Runtime};
use jk_secrets::Key;
use jk_store::Store;

const SERVER: &str = r#"
import http.server, json, os, sys
class H(http.server.BaseHTTPRequestHandler):
    def reply(self):
        if self.path == "/health":
            body = b'{"ok":true}'
        elif self.path == "/me":
            body = json.dumps({"auth": self.headers.get("Authorization", "")}).encode()
        else:
            self.send_response(404)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    do_GET = reply
    do_POST = reply
    def log_message(self, fmt, *args):
        sys.stderr.write("request " + (fmt % args) + "\n")
        sys.stderr.flush()
server = http.server.HTTPServer(("127.0.0.1", int(os.environ["PORT"])), H)
print("ready", flush=True)
server.serve_forever()
"#;

struct Project {
    dir: PathBuf,
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").expect("bind").local_addr().expect("addr").port()
}

async fn serving(name: &str) -> (Project, Runtime, String, u16) {
    let dir = std::env::temp_dir().join(format!("jk-probe-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("mkdir");
    let dir = std::fs::canonicalize(&dir).expect("canonical");
    std::fs::write(dir.join("server.py"), SERVER).expect("write");
    let port = free_port();
    let config = parse(&format!(
        "[apps.web]\ncommand = [\"python3\", \"server.py\"]\nenv = {{ PORT = \"{port}\" }}\nreadiness = [\"ready\"]\nchecks = [{{ name = \"health\", url = \"/health\", expect_status = 200 }}, {{ name = \"me\", url = \"/me\", expect_contains = \"auth\" }}]\n"
    ))
    .expect("config");
    let loaded = Loaded { apps: config.apps, runtime: config.runtime, project_dir: dir.clone(), state_dir: dir.join(".state") };
    let runtime = Runtime::with_base_env(loaded, BaseEnv::parent());
    let started = runtime.start(StartRequest { app: "web".into(), ..StartRequest::default() }, false).await.expect("start");
    let ready = runtime
        .wait_for_log(&WaitForLogRequest {
            process_id: started.process_id.clone(),
            ready: true,
            timeout_ms: 20_000,
            ..WaitForLogRequest::default()
        })
        .await
        .expect("wait");
    assert!(ready.matched, "server did not start: {ready:?}");
    (Project { dir }, runtime, started.process_id, port)
}

fn probe(id: &str, url: &str) -> ProbeRequest {
    ProbeRequest { process_id: id.into(), url: url.into(), settle_ms: 200, ..ProbeRequest::default() }
}

#[tokio::test]
async fn probes_report_responses_logs_and_suggested_checks() {
    let (_project, runtime, id, port) = serving("basic").await;
    let health = runtime.probe(&probe(&id, "/health")).await.expect("probe");
    assert!(health.ok, "{health:?}");
    assert_eq!((health.status, health.status_text.as_str(), health.body.as_str()), (200, "200 OK", "{\"ok\":true}"));
    assert_eq!(health.url, format!("http://127.0.0.1:{port}/health"));
    assert_eq!(health.headers["Content-Type"], "application/json");
    assert!(health.logs.iter().any(|l| l.line.contains("GET /health")), "{:?}", health.logs);
    let check = health.check.expect("check");
    assert_eq!((check.name.as_str(), check.url.as_str(), check.method.as_str(), check.expect_status), ("health", "/health", "", 200));
    let missing = runtime.probe(&probe(&id, "/nope")).await.expect("404");
    assert!(!missing.ok);
    assert_eq!(missing.failures, ["status 404"]);
    let expected = runtime.probe(&ProbeRequest { expect_contains: "nothing".into(), ..probe(&id, "/health") }).await.expect("expect");
    assert_eq!(expected.failures, ["body does not contain \"nothing\""]);
    let post = runtime.probe(&ProbeRequest { method: "post".into(), ..probe(&id, "/health") }).await.expect_err("needs confirmation");
    assert!(matches!(&post, Error::Confirm(reason) if reason == "POST requests can change data"), "{post}");
    let confirmed = runtime
        .probe(&ProbeRequest { method: "POST".into(), confirmed: true, body: "{\"a\":1}".into(), ..probe(&id, "/health") })
        .await
        .expect("post");
    assert!(confirmed.ok);
    assert_eq!(confirmed.check.expect("check").name, "post-health");
    let remote = runtime.probe(&probe(&id, "http://example.invalid/x")).await.expect_err("remote");
    assert_eq!(
        remote.to_string(),
        "confirmation_required: the target example.invalid is not on this machine. Ask the user to approve this request, then call again with confirmed=true."
    );
    let tcp = runtime.probe(&ProbeRequest { tcp: "127.0.0.1:$PORT".into(), ..probe(&id, "") }).await.expect("tcp");
    assert!(tcp.ok, "{tcp:?}");
    let tcp_check = tcp.check.expect("check");
    assert_eq!((tcp_check.name, tcp_check.tcp), (format!("tcp-127-0-0-1-{port}"), "127.0.0.1:$PORT".to_owned()));
    assert!(runtime.probe(&ProbeRequest { credential: "dev".into(), ..probe(&id, "/me") }).await.is_err());
    let checks = runtime.run_checks(&RunChecksRequest { app: "web".into(), ..RunChecksRequest::default() }).await.expect("checks");
    assert_eq!((checks.passed, checks.failed, checks.app.as_str()), (2, 0, "web"), "{checks:?}");
    let named = runtime
        .run_checks(&RunChecksRequest { process_id: id.clone(), names: vec!["ghost".into()], ..RunChecksRequest::default() })
        .await
        .expect_err("ghost");
    assert_eq!(named.to_string(), "no checks named ghost on app \"web\" mode \"\"");
    runtime.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn credentials_are_attached_scrubbed_and_gated() {
    let (_project, runtime, id, _) = serving("creds").await;
    let store = Arc::new(Store::open_in_memory().expect("store"));
    let project = store.create_project("shop").expect("project").id;
    let keys: Arc<dyn KeySource> = Arc::new(Key::from_bytes([9; 32]));
    let service = Service::new(store, keys);
    let token = CredentialField { name: "token".into(), kind: "bearer".into(), value: "tok-abcdef".into(), ..CredentialField::default() };
    service
        .upsert(
            &project,
            UpsertCredentialRequest {
                name: "dev".into(),
                default: true,
                fields: vec![token.clone()],
                ..UpsertCredentialRequest::default()
            },
        )
        .await
        .expect("dev");
    service
        .upsert(
            &project,
            UpsertCredentialRequest {
                name: "live".into(),
                environment: "production".into(),
                fields: vec![token],
                ..UpsertCredentialRequest::default()
            },
        )
        .await
        .expect("live");
    runtime.set_credentials(service.scope(&project));
    let me = runtime.probe(&probe(&id, "/me")).await.expect("probe");
    assert_eq!(me.body, "{\"auth\": \"Bearer [credential:dev.token]\"}");
    assert_eq!((me.credential.as_str(), me.credential_status.as_str()), ("dev", "ok"));
    assert!(me.check.expect("check").credential.is_empty());
    let prod = runtime.probe(&ProbeRequest { credential: "live".into(), ..probe(&id, "/me") }).await.expect_err("prod gate");
    assert!(prod.to_string().contains("credential profile live is tagged production"), "{prod}");
    let none = runtime.probe(&ProbeRequest { credential: "none".into(), ..probe(&id, "/me") }).await.expect("none");
    assert_eq!(none.body, "{\"auth\": \"\"}");
    let missing = runtime.probe(&probe(&id, "/me?x=${cred:nope}")).await.expect_err("missing field");
    assert_eq!(missing.to_string(), "credential profile \"dev\" has no value for nope");
    assert_eq!(runtime.process_base(&id, 0).expect("base").host_str(), Some("127.0.0.1"));
    runtime.shutdown().await.expect("shutdown");
}
