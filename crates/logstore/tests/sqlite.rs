use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use jk_logs::{Entry, InstanceRecord, Query, Sink, Stream, StreamFilter};
use jk_logstore::{Retention, SqliteSink};
use rusqlite::Connection;

struct TempDb(PathBuf);

impl TempDb {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("jk-logstore-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Self(dir.join("nested").join("logs.db"))
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        if let Some(dir) = self.0.parent().and_then(|nested| nested.parent()) {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

fn entry(id: u64, stream: Stream, line: &str) -> Entry {
    Entry { id, timestamp: Timestamp::now(), stream, line: line.into() }
}

fn instance(process: &str, run: &str, exited: Option<i32>) -> InstanceRecord {
    InstanceRecord {
        process_id: process.into(),
        instance_id: run.into(),
        command: "npm".into(),
        workdir: "/app".into(),
        profile: "node".into(),
        started_at: Timestamp::from_second(1_700_000_000).expect("valid"),
        pid: Some(4242),
        exited_at: exited.map(|_| Timestamp::from_second(1_700_000_100).expect("valid")),
        exit_code: exited,
    }
}

fn lines(entries: &[Entry]) -> Vec<&str> {
    entries.iter().map(|entry| entry.line.as_str()).collect()
}

#[test]
fn round_trip_preserves_order_streams_and_timestamps() {
    let db = TempDb::new("roundtrip");
    let sink = SqliteSink::open(&db.0).expect("opens");
    let first = entry(0, Stream::Stdout, "out");
    sink.append("p", &first);
    sink.append("p", &entry(1, Stream::Stderr, "err"));
    sink.append("other", &entry(0, Stream::Stdout, "elsewhere"));
    sink.flush();
    let stored = sink.query("p", &Query::default()).expect("query");
    assert_eq!(lines(&stored), ["out", "err"]);
    assert_eq!(stored[1].stream, Stream::Stderr);
    assert_eq!(stored[0].timestamp, first.timestamp);
    sink.close().expect("closes");
}

#[test]
fn data_survives_reopen() {
    let db = TempDb::new("reopen");
    {
        let sink = SqliteSink::open(&db.0).expect("opens");
        sink.append("p", &entry(0, Stream::Stdout, "persisted"));
        sink.close().expect("close flushes");
    }
    let sink = SqliteSink::open(&db.0).expect("reopens");
    assert_eq!(lines(&sink.query("p", &Query::default()).expect("query")), ["persisted"]);
}

#[test]
fn new_databases_use_incremental_auto_vacuum() {
    let db = TempDb::new("vacuum");
    SqliteSink::open(&db.0).expect("opens").close().expect("closes");
    let mode: i64 = Connection::open(&db.0).expect("open").query_row("PRAGMA auto_vacuum", [], |row| row.get(0)).expect("pragma");
    assert_eq!(mode, 2);
}

#[test]
fn query_filters_by_stream_text_bounds_and_limit() {
    let db = TempDb::new("filters");
    let sink = SqliteSink::open(&db.0).expect("opens");
    let rows = [
        (Stream::Stdout, "GET /a 200"),
        (Stream::Stderr, "warn: 50% disk"),
        (Stream::Stdout, "GET /b 500"),
        (Stream::Stdout, "under_score"),
    ];
    for (id, (stream, line)) in rows.into_iter().enumerate() {
        sink.append("p", &entry(id as u64, stream, line));
    }
    sink.flush();
    let only_err = sink.query("p", &Query { stream: StreamFilter::Stderr, ..Query::default() }).expect("query");
    assert_eq!(lines(&only_err), ["warn: 50% disk"]);
    let get = sink.query("p", &Query { contains: Some("GET".into()), ..Query::default() }).expect("query");
    assert_eq!(lines(&get), ["GET /a 200", "GET /b 500"]);
    let percent = sink.query("p", &Query { contains: Some("50%".into()), ..Query::default() }).expect("query");
    assert_eq!(lines(&percent), ["warn: 50% disk"]);
    let underscore = sink.query("p", &Query { contains: Some("r_s".into()), ..Query::default() }).expect("query");
    assert_eq!(lines(&underscore), ["under_score"]);
    let before = sink.query("p", &Query { before_id: Some(2), ..Query::default() }).expect("query");
    assert_eq!(lines(&before), ["GET /a 200", "warn: 50% disk"]);
    let tail = sink.query("p", &Query { lines: 2, ..Query::default() }).expect("query");
    assert_eq!(lines(&tail), ["GET /b 500", "under_score"]);
}

#[test]
fn concurrent_appends_from_many_threads() {
    let db = TempDb::new("concurrent");
    let sink = SqliteSink::open(&db.0).expect("opens");
    let threads: Vec<_> = (0..8)
        .map(|worker| {
            let sink = Arc::clone(&sink);
            std::thread::spawn(move || {
                for id in 0..250 {
                    sink.append(&format!("p{worker}"), &entry(id, Stream::Stdout, "x"));
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().expect("writer");
    }
    sink.flush();
    let total: usize = (0..8).map(|worker| sink.query(&format!("p{worker}"), &Query::default()).expect("query").len()).sum();
    assert_eq!(total + sink.dropped() as usize, 2000);
    assert!(total > 0);
}

#[test]
fn instances_track_open_runs_for_adoption() {
    let db = TempDb::new("instances");
    let sink = SqliteSink::open(&db.0).expect("opens");
    sink.record_instance(&instance("p1", "run_1", None)).expect("records");
    sink.record_instance(&instance("p2", "run_2", None)).expect("records");
    sink.record_instance(&instance("p2", "run_2", Some(0))).expect("records exit");
    sink.record_instance(&instance("p3", "run_3", Some(1))).expect("records exit-only");
    sink.flush();
    let open = sink.open_instances().expect("open instances");
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].process_id, "p1");
    assert_eq!(open[0].pid, Some(4242));
    assert_eq!(open[0].started_at, Timestamp::from_second(1_700_000_000).expect("valid"));
}

#[test]
fn delete_process_removes_entries_and_instances_synchronously() {
    let db = TempDb::new("delete");
    let sink = SqliteSink::open(&db.0).expect("opens");
    sink.append("p", &entry(0, Stream::Stdout, "gone"));
    sink.append("keep", &entry(0, Stream::Stdout, "kept"));
    sink.record_instance(&instance("p", "run", None)).expect("records");
    sink.delete_process("p").expect("deletes");
    assert!(sink.query("p", &Query::default()).expect("query").is_empty());
    assert!(sink.open_instances().expect("instances").is_empty());
    assert_eq!(lines(&sink.query("keep", &Query::default()).expect("query")), ["kept"]);
}

#[test]
fn retain_by_age_removes_old_entries() {
    let db = TempDb::new("age");
    let sink = SqliteSink::open(&db.0).expect("opens");
    let old = Entry { timestamp: Timestamp::now() - jiff::SignedDuration::from_hours(48), ..entry(0, Stream::Stdout, "old") };
    sink.append("p", &old);
    sink.append("p", &entry(1, Stream::Stdout, "fresh"));
    sink.flush();
    sink.retain(Retention { max_age: Some(Duration::from_secs(24 * 3600)), max_bytes: None }).expect("retains");
    assert_eq!(lines(&sink.query("p", &Query::default()).expect("query")), ["fresh"]);
}

#[test]
fn retain_by_size_trims_oldest_first() {
    let db = TempDb::new("size");
    let sink = SqliteSink::open(&db.0).expect("opens");
    let payload = "y".repeat(2048);
    for id in 0..3000 {
        sink.append("p", &entry(id, Stream::Stdout, &format!("{id} {payload}")));
        if id % 500 == 0 {
            sink.flush();
        }
    }
    sink.flush();
    sink.retain(Retention { max_age: None, max_bytes: Some(1024 * 1024) }).expect("retains");
    let left = sink.query("p", &Query::default()).expect("query");
    assert!(!left.is_empty());
    assert!(left.len() < 3000);
    assert_eq!(left.last().map(|entry| entry.id), Some(2999));
    let size = std::fs::metadata(&db.0).expect("metadata").len();
    let wal = std::fs::metadata(db.0.with_extension("db-wal")).map_or(0, |meta| meta.len());
    assert!(size + wal <= 2 * 1024 * 1024, "database is {size} bytes plus {wal} bytes of wal");
}

#[test]
fn opens_databases_from_before_the_pid_column() {
    let db = TempDb::new("legacy");
    std::fs::create_dir_all(db.0.parent().expect("parent")).expect("mkdir");
    let legacy = Connection::open(&db.0).expect("create");
    legacy
        .execute_batch(
            "CREATE TABLE entries(process_id TEXT NOT NULL, id INTEGER NOT NULL, ts INTEGER NOT NULL, stream TEXT NOT NULL, line TEXT NOT NULL, PRIMARY KEY(process_id, id)) WITHOUT ROWID;
             CREATE TABLE instances(process_id TEXT NOT NULL, instance_id TEXT NOT NULL, command TEXT NOT NULL, workdir TEXT NOT NULL, profile TEXT NOT NULL, started_at INTEGER NOT NULL, exited_at INTEGER, exit_code INTEGER, PRIMARY KEY(process_id, instance_id)) WITHOUT ROWID;
             INSERT INTO instances VALUES ('old', 'run_old', 'go', '/w', 'go', 1, NULL, NULL);
             INSERT INTO entries VALUES ('old', 0, 1700000000000000000, 'stdout', 'from go');",
        )
        .expect("legacy schema");
    drop(legacy);
    let sink = SqliteSink::open(&db.0).expect("migrates");
    let open = sink.open_instances().expect("instances");
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].pid, None);
    let entries = sink.query("old", &Query::default()).expect("query");
    assert_eq!(lines(&entries), ["from go"]);
    assert_eq!(entries[0].timestamp, Timestamp::from_second(1_700_000_000).expect("valid"));
}

#[test]
fn closed_sink_rejects_reads_and_drops_writes() {
    let db = TempDb::new("closed");
    let sink = SqliteSink::open(&db.0).expect("opens");
    sink.close().expect("closes");
    assert!(sink.query("p", &Query::default()).is_err());
    assert!(sink.delete_process("p").is_err());
    assert!(sink.record_instance(&instance("p", "r", None)).is_err());
    sink.append("p", &entry(0, Stream::Stdout, "late"));
    assert_eq!(sink.dropped(), 1);
}

#[test]
fn janitor_applies_the_last_retention() {
    let db = TempDb::new("janitor");
    let sink = SqliteSink::open(&db.0).expect("opens");
    sink.retain(Retention { max_age: Some(Duration::from_secs(3600)), max_bytes: None }).expect("initial retain");
    let old = Entry { timestamp: Timestamp::now() - jiff::SignedDuration::from_hours(2), ..entry(0, Stream::Stdout, "stale") };
    sink.append("p", &old);
    sink.flush();
    let janitor = sink.start_janitor(Duration::from_millis(30));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !sink.query("p", &Query::default()).expect("query").is_empty() {
        assert!(std::time::Instant::now() < deadline, "janitor never ran");
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(janitor);
}
