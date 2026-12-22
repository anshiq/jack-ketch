use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jk_logs::{Entry, InstanceRecord, Query, Sink, SinkError, parse_level};
use serde::Serialize;

use crate::worker::Batcher;

const STDOUT_QUEUE: usize = 512;
const OTLP_QUEUE: usize = 512;
const OTLP_BATCH: usize = 100;
const OTLP_FLUSH_EVERY: Duration = Duration::from_millis(200);
const OTLP_TIMEOUT: Duration = Duration::from_secs(5);

pub trait Forwarder: Send + Sync {
    fn forward(&self, process_id: &str, entry: &Entry);

    fn dropped(&self) -> u64;

    fn close(&self);
}

pub struct Tee {
    primary: Option<Arc<dyn Sink>>,
    forwarders: Vec<Arc<dyn Forwarder>>,
}

impl Tee {
    pub fn new(primary: Option<Arc<dyn Sink>>, forwarders: Vec<Arc<dyn Forwarder>>) -> Self {
        Self { primary, forwarders }
    }

    pub fn forward_dropped(&self) -> u64 {
        self.forwarders.iter().map(|forwarder| forwarder.dropped()).sum()
    }

    fn primary(&self) -> Result<&Arc<dyn Sink>, SinkError> {
        self.primary.as_ref().ok_or_else(|| SinkError("tee sink has no primary sink".into()))
    }
}

impl Sink for Tee {
    fn append(&self, process_id: &str, entry: &Entry) {
        if let Some(primary) = &self.primary {
            primary.append(process_id, entry);
        }
        for forwarder in &self.forwarders {
            forwarder.forward(process_id, entry);
        }
    }

    fn query(&self, process_id: &str, query: &Query) -> Result<Vec<Entry>, SinkError> {
        self.primary()?.query(process_id, query)
    }

    fn delete_process(&self, process_id: &str) -> Result<(), SinkError> {
        self.primary()?.delete_process(process_id)
    }

    fn record_instance(&self, record: &InstanceRecord) -> Result<(), SinkError> {
        self.primary.as_ref().map_or(Ok(()), |primary| primary.record_instance(record))
    }

    fn close(&self) -> Result<(), SinkError> {
        let closed = self.primary.as_ref().map_or(Ok(()), |primary| primary.close());
        for forwarder in &self.forwarders {
            forwarder.close();
        }
        closed
    }

    fn open_instances(&self) -> Result<Vec<InstanceRecord>, SinkError> {
        self.primary.as_ref().map_or(Ok(Vec::new()), |primary| primary.open_instances())
    }

    fn dropped(&self) -> u64 {
        self.primary.as_ref().map_or(0, |primary| primary.dropped()) + self.forward_dropped()
    }
}

pub struct StdoutForwarder {
    worker: Batcher<Entry>,
}

impl StdoutForwarder {
    pub fn new(writer: impl Write + Send + 'static) -> std::io::Result<Self> {
        let writer = Mutex::new(writer);
        let worker = Batcher::spawn("jk-forward-stdout", STDOUT_QUEUE, 64, OTLP_FLUSH_EVERY, move |entries: Vec<Entry>| {
            let mut writer = writer.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            for entry in entries {
                let _ = writeln!(writer, "{} {} {}", entry.timestamp, entry.stream.as_str(), entry.line);
            }
            let _ = writer.flush();
        })?;
        Ok(Self { worker })
    }

    pub fn stdout() -> std::io::Result<Self> {
        Self::new(std::io::stdout())
    }
}

impl Forwarder for StdoutForwarder {
    fn forward(&self, _process_id: &str, entry: &Entry) {
        self.worker.offer(entry.clone());
    }

    fn dropped(&self) -> u64 {
        self.worker.dropped()
    }

    fn close(&self) {
        self.worker.close();
    }
}

#[derive(Default)]
struct OtlpCounters {
    exported: AtomicU64,
    failed: AtomicU64,
    warned: AtomicBool,
}

pub struct OtlpForwarder {
    endpoint: String,
    worker: Batcher<(String, Entry)>,
    counters: Arc<OtlpCounters>,
}

impl OtlpForwarder {
    pub fn new(host: &str) -> std::io::Result<Self> {
        Self::with_settings(host, OTLP_QUEUE, OTLP_BATCH, OTLP_FLUSH_EVERY)
    }

    pub fn with_settings(host: &str, queue: usize, batch: usize, interval: Duration) -> std::io::Result<Self> {
        let endpoint = normalize_endpoint(host);
        let counters = Arc::new(OtlpCounters::default());
        let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(OTLP_TIMEOUT)).build().into();
        let target = endpoint.clone();
        let shared = Arc::clone(&counters);
        let worker = Batcher::spawn("jk-forward-otlp", queue, batch, interval, move |items: Vec<(String, Entry)>| {
            let count = items.len() as u64;
            let body = match serde_json::to_vec(&payload(&items)) {
                Ok(body) => body,
                Err(_) => {
                    shared.failed.fetch_add(1, Ordering::Relaxed);
                    return;
                }
            };
            match agent.post(&target).header("Content-Type", "application/json").send(&body[..]) {
                Ok(_) => {
                    shared.exported.fetch_add(count, Ordering::Relaxed);
                }
                Err(err) => {
                    shared.failed.fetch_add(1, Ordering::Relaxed);
                    if !shared.warned.swap(true, Ordering::Relaxed) {
                        tracing::warn!(endpoint = %target, %err, "log forward: otlp export failed; dropping batch");
                    }
                }
            }
        })?;
        Ok(Self { endpoint, worker, counters })
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub fn exported(&self) -> u64 {
        self.counters.exported.load(Ordering::Relaxed)
    }

    pub fn failed(&self) -> u64 {
        self.counters.failed.load(Ordering::Relaxed)
    }
}

impl Forwarder for OtlpForwarder {
    fn forward(&self, process_id: &str, entry: &Entry) {
        self.worker.offer((process_id.to_owned(), entry.clone()));
    }

    fn dropped(&self) -> u64 {
        self.worker.dropped()
    }

    fn close(&self) {
        self.worker.close();
    }
}

pub fn normalize_endpoint(host: &str) -> String {
    let host = host.trim();
    if host.is_empty() {
        return "http://localhost:4318/v1/logs".to_owned();
    }
    let url = if host.contains("://") { host.to_owned() } else { format!("http://{host}") };
    let after_scheme = url.split_once("://").map_or("", |(_, rest)| rest);
    if after_scheme.contains('/') { url } else { format!("{}/v1/logs", url.trim_end_matches('/')) }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Payload {
    resource_logs: Vec<ResourceLogs>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ResourceLogs {
    scope_logs: Vec<ScopeLogs>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ScopeLogs {
    log_records: Vec<LogRecord>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LogRecord {
    time_unix_nano: u64,
    severity_number: u8,
    severity_text: String,
    body: AnyValue,
    attributes: Vec<KeyValue>,
}

#[derive(Serialize)]
struct KeyValue {
    key: &'static str,
    value: AnyValue,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AnyValue {
    #[serde(skip_serializing_if = "Option::is_none")]
    string_value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    int_value: Option<i64>,
}

impl AnyValue {
    fn text(value: &str) -> Self {
        Self { string_value: (!value.is_empty()).then(|| value.to_owned()), int_value: None }
    }

    fn number(value: u64) -> Self {
        Self { string_value: None, int_value: i64::try_from(value).ok().filter(|value| *value != 0) }
    }
}

fn payload(items: &[(String, Entry)]) -> Payload {
    let log_records = items
        .iter()
        .map(|(process_id, entry)| {
            let level = parse_level(&entry.line);
            LogRecord {
                time_unix_nano: u64::try_from(entry.timestamp.as_nanosecond()).unwrap_or(0),
                severity_number: match level.map(|level| level.as_str()) {
                    Some("debug") => 5,
                    Some("info") => 9,
                    Some("warn") => 13,
                    Some("error") => 17,
                    _ => 0,
                },
                severity_text: level.map(|level| level.as_str().to_owned()).unwrap_or_default(),
                body: AnyValue::text(&entry.line),
                attributes: vec![
                    KeyValue { key: "process_id", value: AnyValue::text(process_id) },
                    KeyValue { key: "stream", value: AnyValue::text(entry.stream.as_str()) },
                    KeyValue { key: "log.id", value: AnyValue::number(entry.id) },
                ],
            }
        })
        .collect();
    Payload { resource_logs: vec![ResourceLogs { scope_logs: vec![ScopeLogs { log_records }] }] }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jk_logs::Stream;
    use std::io::{BufRead, BufReader, Read};
    use std::net::TcpListener;

    fn entry(id: u64, line: &str) -> Entry {
        Entry { id, timestamp: jiff::Timestamp::from_second(1_700_000_000).expect("valid"), stream: Stream::Stderr, line: line.into() }
    }

    #[test]
    fn endpoint_normalisation() {
        assert_eq!(normalize_endpoint(""), "http://localhost:4318/v1/logs");
        assert_eq!(normalize_endpoint("collector:4318"), "http://collector:4318/v1/logs");
        assert_eq!(normalize_endpoint("https://otel.example.com"), "https://otel.example.com/v1/logs");
        assert_eq!(normalize_endpoint("https://otel.example.com/"), "https://otel.example.com/");
        assert_eq!(normalize_endpoint("http://c:4318/custom/path"), "http://c:4318/custom/path");
    }

    #[test]
    fn payload_shape_matches_otlp_json() {
        let json = serde_json::to_value(payload(&[("proc_1".into(), entry(7, "level=error boom"))])).expect("encodes");
        let record = &json["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0];
        assert_eq!(record["severityNumber"], 17);
        assert_eq!(record["severityText"], "error");
        assert_eq!(record["body"]["stringValue"], "level=error boom");
        assert_eq!(record["timeUnixNano"], 1_700_000_000_000_000_000u64);
        assert_eq!(record["attributes"][0]["value"]["stringValue"], "proc_1");
        assert_eq!(record["attributes"][2]["value"]["intValue"], 7);
    }

    struct VecWriter(Arc<Mutex<Vec<u8>>>);

    impl Write for VecWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("lock").extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn stdout_forwarder_prints_each_entry() {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let forwarder = StdoutForwarder::new(VecWriter(Arc::clone(&buffer))).expect("spawn");
        forwarder.forward("p", &entry(1, "hello"));
        forwarder.close();
        let printed = String::from_utf8(buffer.lock().expect("lock").clone()).expect("utf8");
        assert_eq!(printed, "2023-11-14T22:13:20Z stderr hello\n");
    }

    fn collector(status: &'static str) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = format!("http://{}", listener.local_addr().expect("addr"));
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut length = 0;
            let mut header = String::new();
            while reader.read_line(&mut header).expect("header") > 2 {
                if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().expect("length");
                }
                header.clear();
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).expect("body");
            let mut stream = stream;
            write!(stream, "{status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").expect("respond");
            String::from_utf8(body).expect("utf8")
        });
        (address, handle)
    }

    #[test]
    fn otlp_exports_batches() {
        let (address, server) = collector("HTTP/1.1 200 OK");
        let forwarder = OtlpForwarder::with_settings(&address, 64, 2, Duration::from_secs(60)).expect("spawn");
        forwarder.forward("proc_a", &entry(1, "first"));
        forwarder.forward("proc_a", &entry(2, "second"));
        let body = server.join().expect("collector");
        forwarder.close();
        assert!(body.contains("\"first\"") && body.contains("\"second\""));
        assert_eq!(forwarder.exported(), 2);
        assert_eq!(forwarder.failed(), 0);
    }

    #[test]
    fn otlp_failures_are_counted_not_fatal() {
        let (address, server) = collector("HTTP/1.1 500 Internal Server Error");
        let forwarder = OtlpForwarder::with_settings(&address, 64, 1, Duration::from_secs(60)).expect("spawn");
        forwarder.forward("p", &entry(1, "x"));
        server.join().expect("collector");
        forwarder.close();
        assert_eq!(forwarder.failed(), 1);
        assert_eq!(forwarder.exported(), 0);
    }

    #[test]
    fn unreachable_collector_never_blocks_forwarding() {
        let forwarder = OtlpForwarder::with_settings("http://127.0.0.1:1", 4, 1, Duration::from_millis(10)).expect("spawn");
        let begun = std::time::Instant::now();
        for id in 0..1_000 {
            forwarder.forward("p", &entry(id, "x"));
        }
        assert!(begun.elapsed() < Duration::from_secs(1));
        assert!(forwarder.dropped() > 0);
        forwarder.close();
    }

    struct Recording(Mutex<Vec<String>>);

    impl Sink for Recording {
        fn append(&self, _: &str, entry: &Entry) {
            self.0.lock().expect("lock").push(entry.line.clone());
        }
        fn query(&self, _: &str, _: &Query) -> Result<Vec<Entry>, SinkError> {
            Ok(Vec::new())
        }
        fn delete_process(&self, _: &str) -> Result<(), SinkError> {
            Ok(())
        }
        fn record_instance(&self, _: &InstanceRecord) -> Result<(), SinkError> {
            Ok(())
        }
        fn close(&self) -> Result<(), SinkError> {
            Ok(())
        }
    }

    #[test]
    fn tee_delegates_to_primary_and_forwarders() {
        let primary = Arc::new(Recording(Mutex::new(Vec::new())));
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let stdout: Arc<dyn Forwarder> = Arc::new(StdoutForwarder::new(VecWriter(Arc::clone(&buffer))).expect("spawn"));
        let tee = Tee::new(Some(primary.clone()), vec![stdout]);
        tee.append("p", &entry(1, "both"));
        tee.close().expect("closes");
        assert_eq!(*primary.0.lock().expect("lock"), ["both"]);
        assert!(String::from_utf8_lossy(&buffer.lock().expect("lock")).contains("both"));
    }

    #[test]
    fn tee_without_primary_reports_queries_as_errors() {
        let tee = Tee::new(None, Vec::new());
        assert!(tee.query("p", &Query::default()).is_err());
        assert!(tee.delete_process("p").is_err());
        assert!(tee.open_instances().expect("empty").is_empty());
    }
}
