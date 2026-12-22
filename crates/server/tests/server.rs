use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use jk_engine::{Engine, EngineOptions};
use jk_server::{Server, ServerOptions};
use jk_store::Store;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

struct Harness {
    root: PathBuf,
    server: Arc<Server>,
    engine: Engine,
}

impl Harness {
    async fn start(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("jk-server-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("ws")).expect("dirs");
        let store = Arc::new(Store::open(root.join("state.db")).expect("store"));
        let engine = Engine::new(store, EngineOptions { data_dir: root.clone(), version: "test".into(), keys: None });
        let options = ServerOptions {
            socket_path: jk_paths::socket_in(&root),
            token_path: root.join("token"),
            tcp_addr_path: root.join("tcp.addr"),
            version: "test".into(),
            webui_dir: None,
        };
        let server = Server::new(engine.clone(), options);
        let listener = server.bind_local().expect("bind");
        let local = Arc::clone(&server);
        tokio::spawn(async move { local.serve_local(listener).await });
        Self { root, server, engine }
    }

    fn workspace(&self) -> PathBuf {
        self.root.join("ws")
    }

    async fn call(&self, method: &str, body: Value) -> (u16, Value) {
        let stream = jk_ipc::connect(&jk_paths::socket_in(&self.root)).await.expect("connect");
        request(stream, method, body, None).await
    }

    async fn stop(self) {
        self.engine.close().await;
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

async fn request<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    mut stream: S,
    method: &str,
    body: Value,
    token: Option<&str>,
) -> (u16, Value) {
    let payload = body.to_string();
    let auth = token.map(|t| format!("Authorization: Bearer {t}\r\n")).unwrap_or_default();
    let prefix = if token.is_some() { "/api" } else { "" };
    let head = format!(
        "POST {prefix}/jackketch.v1.{method} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\n{auth}Content-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    );
    stream.write_all(head.as_bytes()).await.expect("write");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.expect("read");
    let text = String::from_utf8_lossy(&raw).into_owned();
    let status = text.split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    let body = text.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or_default();
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
}

async fn resolve(h: &Harness) -> String {
    let (status, body) = h.call("ProjectService/Resolve", json!({"path": h.workspace()})).await;
    assert_eq!(status, 200, "{body}");
    body["workspaceId"].as_str().expect("workspace id").to_owned()
}

fn shell(script: &str) -> Vec<String> {
    if cfg!(windows) {
        let script = script.replace("; ", "& ").replace("sleep 30", "ping -n 30 127.0.0.1 >NUL");
        vec!["cmd.exe".into(), "/D".into(), "/C".into(), script]
    } else {
        vec!["/bin/sh".into(), "-c".into(), script.into()]
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn version_and_unknown_method() {
    let h = Harness::start("version").await;
    let (status, body) = h.call("SystemService/GetVersion", json!({})).await;
    assert_eq!(status, 200);
    assert_eq!(body["apiVersion"], "v1");
    let (status, body) = h.call("Nope/Method", json!({})).await;
    assert_eq!(status, 404);
    assert_eq!(body["code"], "not_found");
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn start_logs_and_stop_a_process() {
    let h = Harness::start("process").await;
    let workspace = resolve(&h).await;
    let (status, started) =
        h.call("ProcessService/Start", json!({"workspace_id": workspace, "command": shell("echo alpha; echo beta; sleep 30")})).await;
    assert_eq!(status, 200, "{started}");
    let id = started["processId"].as_str().expect("process id").to_owned();
    let (status, waited) = h.call("LogService/WaitForLog", json!({"processId": id, "contains": "beta", "timeoutMs": 5000})).await;
    assert_eq!(status, 200, "{waited}");
    let (_, logs) = h.call("LogService/GetLogs", json!({"processId": id})).await;
    let lines: Vec<&str> = logs["entries"].as_array().expect("entries").iter().filter_map(|e| e["line"].as_str()).collect();
    assert_eq!(lines, ["alpha", "beta"]);
    let (_, list) = h.call("ProcessService/List", json!({"workspaceId": workspace})).await;
    let processes = list["processes"].as_array().expect("processes");
    let listed = processes.iter().find(|p| p["processId"] == id.as_str()).expect("listed process");
    assert_eq!((listed["id"].as_str(), listed["workspaceId"].as_str()), (Some(id.as_str()), Some(workspace.as_str())));
    let snake: Vec<&String> = processes.iter().filter_map(Value::as_object).flat_map(|p| p.keys()).filter(|k| k.contains('_')).collect();
    assert!(snake.is_empty(), "snake_case keys in {list}");
    let decoded: Vec<jk_proto::Process> = serde_json::from_value(list["processes"].clone()).expect("processes decode as jk_proto::Process");
    assert!(decoded.iter().any(|p| p.id == id));
    let (status, stopped) = h.call("ProcessService/Stop", json!({"processId": id})).await;
    assert_eq!(status, 200, "{stopped}");
    assert!(stopped["process"]["exitedAt"].is_string());
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn config_round_trip_and_stale_revision() {
    let h = Harness::start("config").await;
    let workspace = resolve(&h).await;
    let (_, config) = h.call("ConfigService/GetConfig", json!({"workspaceId": workspace})).await;
    assert_eq!(config["configFormat"], "toml");
    let revision = config["revision"].as_i64().unwrap_or_default();
    let text = "[apps.web]\ncommand = [\"/bin/sh\", \"-c\", \"sleep 30\"]\n";
    let (status, applied) = h.call("ConfigService/Apply", json!({"workspaceId": workspace, "toml": text, "baseRevision": revision})).await;
    assert_eq!(status, 200, "{applied}");
    let first = applied["revision"].as_i64().expect("revision");
    assert!(first > revision);
    let (_, config) = h.call("ConfigService/GetConfig", json!({"workspaceId": workspace})).await;
    assert!(config["apps"]["web"].is_object(), "{config}");
    let newer = text.replace("sleep 30", "sleep 31");
    let (status, applied) = h.call("ConfigService/Apply", json!({"workspaceId": workspace, "toml": newer, "baseRevision": first})).await;
    assert_eq!(status, 200, "{applied}");
    let (status, stale) = h.call("ConfigService/Apply", json!({"workspaceId": workspace, "toml": text, "baseRevision": first})).await;
    assert_eq!(status, 409, "{stale}");
    assert_eq!(stale["code"], "stale_revision");
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn credential_writes_need_the_web_ui() {
    let h = Harness::start("creds").await;
    let workspace = resolve(&h).await;
    let (status, listed) = h.call("CredentialService/List", json!({"workspaceId": workspace})).await;
    assert_eq!(status, 200, "{listed}");
    assert!(listed["hint"].as_str().is_some_and(|s| !s.is_empty()));
    let (status, denied) =
        h.call("CredentialService/Upsert", json!({"workspaceId": workspace, "profile": {"name": "x", "fields": []}})).await;
    assert_eq!(status, 403, "{denied}");
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn tcp_requires_the_bearer_token() {
    let h = Harness::start("tcp").await;
    let address = h.server.serve_tcp("127.0.0.1:0").expect("tcp");
    let token = std::fs::read_to_string(h.root.join("token")).expect("token");
    let (status, _) = request(TcpStream::connect(&address).await.expect("tcp"), "SystemService/Health", json!({}), Some("wrong")).await;
    assert_eq!(status, 401);
    let (status, body) =
        request(TcpStream::connect(&address).await.expect("tcp"), "SystemService/Health", json!({}), Some(token.trim())).await;
    assert_eq!(status, 200, "{body}");
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn realtime_stream_says_hello_and_sends_process_snapshots() {
    let h = Harness::start("realtime").await;
    let workspace = resolve(&h).await;
    let mut stream = jk_ipc::connect(&jk_paths::socket_in(&h.root)).await.expect("connect");
    let head = "POST /jackketch.v1.RealtimeService/Connect HTTP/1.1\r\nHost: x\r\nContent-Length: 2\r\n\r\n{}";
    stream.write_all(head.as_bytes()).await.expect("write");
    let mut reader = BufReader::new(stream);
    let mut hello = None;
    let mut line = String::new();
    while reader.read_line(&mut line).await.expect("line") > 0 {
        if let Ok(value) = serde_json::from_str::<Value>(line.trim().trim_start_matches(|c: char| c.is_ascii_hexdigit()).trim())
            && value["kind"] == "hello"
        {
            hello = Some(value);
            break;
        }
        line.clear();
    }
    let hello = hello.expect("hello frame");
    let stream_id = hello["streamId"].as_str().expect("stream id").to_owned();
    let (status, body) = h
        .call(
            "RealtimeService/Subscribe",
            json!({"streamId": stream_id, "sub": "p1", "topic": "processes", "params": {"workspaceId": workspace}}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let mut snapshot = false;
    for _ in 0..50 {
        line.clear();
        let read = tokio::time::timeout(Duration::from_secs(2), reader.read_line(&mut line)).await;
        if !matches!(read, Ok(Ok(n)) if n > 0) {
            break;
        }
        if line.contains("\"sub\":\"p1\"") {
            snapshot = true;
            break;
        }
    }
    assert!(snapshot, "no processes frame for the subscription");
    h.stop().await;
}
