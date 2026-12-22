use jk_proto::api::{GetLogsResult, LogEntry, SendStdinResult, StartRequest, StartResult, StatusResult, WaitForLogResult};
use serde_json::json;

#[test]
fn empty_optional_fields_are_omitted_like_go() {
    let result = StartResult {
        process_id: "proc_1".into(),
        instance_id: "run_1".into(),
        status: "running".into(),
        command: "npm".into(),
        workdir: "/srv".into(),
        ..StartResult::default()
    };
    assert_eq!(
        serde_json::to_value(&result).expect("json"),
        json!({"process_id": "proc_1", "instance_id": "run_1", "status": "running", "command": "npm", "workdir": "/srv"})
    );
    let status = StatusResult { process_id: "p".into(), status: "exited".into(), exit_code: Some(0), ..StatusResult::default() };
    assert_eq!(
        serde_json::to_value(&status).expect("json"),
        json!({"process_id": "p", "status": "exited", "command": "", "workdir": "", "exit_code": 0, "restarts": 0, "stdout_lines": 0, "stderr_lines": 0})
    );
    assert_eq!(serde_json::to_value(WaitForLogResult::default()).expect("json"), json!({"matched": false}));
}

#[test]
fn renamed_fields_keep_go_names() {
    let logs = GetLogsResult {
        entries: vec![LogEntry { id: 3, line: "x".into(), count: 2, ..LogEntry::default() }],
        compacted: 1,
        ..GetLogsResult::default()
    };
    let value = serde_json::to_value(&logs).expect("json");
    assert_eq!(value["compacted_lines"], 1);
    assert_eq!(value["entries"][0], json!({"id": 3, "timestamp": "", "stream": "", "line": "x", "count": 2}));
    assert_eq!(serde_json::to_value(SendStdinResult { written: 4 }).expect("json"), json!({"written_bytes": 4}));
}

#[test]
fn requests_accept_partial_input() {
    let request: StartRequest = serde_json::from_value(json!({"app": "api", "env": ["A=1"]})).expect("request");
    assert_eq!((request.app.as_str(), request.env.as_slice(), request.mode.as_str()), ("api", ["A=1".to_owned()].as_slice(), ""));
}
