use std::sync::Arc;

use jk_engine::{Engine, EngineOptions};
use jk_mcp::{Call, Options, Outcome, handler};
use jk_server::{Server, ServerOptions};
use jk_store::Store;
use serde_json::{Map, Value, json};

struct Daemon {
    root: std::path::PathBuf,
    engine: Engine,
}

async fn daemon(name: &str) -> Daemon {
    let root = std::env::temp_dir().join(format!("jk-mcp-{name}-{}", std::process::id()));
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
    tokio::spawn(async move { server.serve_local(listener).await });
    Daemon { root, engine }
}

fn args(value: Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

async fn call(tools: &jk_mcp::Tools, name: &str, value: Value) -> Value {
    match tools.dispatch(name, &Call::plain(args(value))).await {
        Ok(Outcome::Done(value)) => value,
        Ok(Outcome::Input(requests)) => panic!("{name} asked for input: {requests}"),
        Err(err) => json!({"__error": err}),
    }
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
async fn tools_drive_a_real_daemon() {
    let d = daemon("drive").await;
    let options = Options {
        workspace: Some(d.root.join("ws").display().to_string()),
        socket: Some(jk_paths::socket_in(&d.root)),
        version: "test".into(),
        ..Options::default()
    };
    let (handler, opened) = handler(&options);
    let tools = handler.tools().await.expect("connected");
    assert!(opened.get().is_some_and(|b| b.scope().is_some()));

    let started = call(
        &tools,
        "start_process",
        json!({"command": shell("echo ready-now; sleep 30")[0], "args": shell("echo ready-now; sleep 30")[1..], "timeout_ms": 2000}),
    )
    .await;
    let id = started["process_id"].as_str().expect("process id").to_owned();
    assert_eq!(started["status"], "running", "{started}");

    let waited = call(&tools, "wait_for_log", json!({"process_id": id, "contains": "ready-now", "timeout_ms": 3000})).await;
    assert_eq!(waited["matched"], true, "{waited}");
    let logs = call(&tools, "get_logs", json!({"process_id": id})).await;
    assert_eq!(logs["entries"][0]["line"], "ready-now");
    let listed = call(&tools, "list_processes", json!({})).await;
    assert!(listed["processes"].as_array().is_some_and(|p| p.iter().any(|x| x["process_id"] == id.as_str())), "{listed}");
    let status = call(&tools, "process_status", json!({"process_id": id})).await;
    assert_eq!(status["status"], "running");

    let applied = call(&tools, "apply_config", json!({"toml": "[apps.api]\ncommand = [\"sh\", \"-c\", \"sleep 30\"]\n"})).await;
    assert_eq!(applied["applied"], true, "{applied}");
    let apps = call(&tools, "list_apps", json!({})).await;
    assert_eq!(apps["apps"][0]["name"], "api", "{apps}");
    let stale = call(&tools, "apply_config", json!({"toml": "[apps.api]\ncommand = [\"true\"]\n", "base_revision": 99})).await;
    assert!(stale["__error"].as_str().is_some_and(|e| e.contains("stale_revision")), "{stale}");

    let stopped = call(&tools, "stop_process", json!({"process_id": id})).await;
    assert_eq!(stopped["status"], "stopped");
    let failing =
        call(&tools, "start_process", json!({"command": shell("exit 4")[0], "args": shell("exit 4")[1..], "timeout_ms": 3000})).await;
    assert_eq!(failing["wait"]["exit_code"], 4, "{failing}");
    assert!(failing["diagnosis"].is_object(), "{failing}");

    let unknown = call(&tools, "process_status", json!({"process_id": "proc_nope"})).await;
    assert!(unknown["__error"].is_string());
    let info = call(&tools, "get_project_info", json!({})).await;
    assert_eq!(info["configFormat"], "toml");
    assert_eq!(info["mode"], "daemon");

    if let Some(bridge) = opened.get() {
        bridge.close().await;
    }
    d.engine.close().await;
    let _ = std::fs::remove_dir_all(&d.root);
}

#[tokio::test(flavor = "multi_thread")]
async fn unbound_sessions_ask_for_a_workspace() {
    let d = daemon("unbound").await;
    let options = Options { workspace: None, socket: Some(jk_paths::socket_in(&d.root)), version: "test".into(), ..Options::default() };
    let (handler, _) = handler(&options);
    let tools = handler.tools().await.expect("connected");
    if tools.bridge.scope().is_none() {
        let listed = call(&tools, "list_processes", json!({})).await;
        assert!(listed["__error"].as_str().is_some_and(|e| e.contains("set_workspace")), "{listed}");
    }
    let bound = call(&tools, "set_workspace", json!({"path": d.root.join("ws").display().to_string()})).await;
    assert!(bound["workspace_id"].as_str().is_some_and(|w| w.starts_with("ws_")), "{bound}");
    let listed = call(&tools, "list_processes", json!({})).await;
    assert!(listed["processes"].is_array(), "{listed}");
    let relative = call(&tools, "set_workspace", json!({"path": "relative/dir"})).await;
    assert!(relative["__error"].as_str().is_some_and(|e| e.contains("absolute")));
    d.engine.close().await;
    let _ = std::fs::remove_dir_all(&d.root);
}
