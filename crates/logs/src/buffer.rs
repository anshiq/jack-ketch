use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};

use jiff::Timestamp;
use tokio::sync::watch;

use crate::{Entry, Sink, Stream, StreamFilter};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    pub stream: StreamFilter,
    pub lines: usize,
    pub contains: Option<String>,
    pub before_id: Option<u64>,
    pub from_id: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueryResult {
    pub entries: Vec<Entry>,
    pub available: usize,
    pub truncated: bool,
}

struct Buffers {
    next_id: u64,
    capacity: usize,
    stdout: VecDeque<Entry>,
    stderr: VecDeque<Entry>,
}

impl Buffers {
    fn ring(&mut self, stream: Stream) -> &mut VecDeque<Entry> {
        match stream {
            Stream::Stdout => &mut self.stdout,
            Stream::Stderr => &mut self.stderr,
        }
    }

    fn merged_from(&self, first_id: u64) -> Vec<Entry> {
        let stdout = tail_from(&self.stdout, first_id);
        let stderr = tail_from(&self.stderr, first_id);
        merge(stdout, stderr)
    }
}

pub struct ProcessLogs {
    process_id: String,
    buffers: Mutex<Buffers>,
    appended: watch::Sender<u64>,
    sink: Option<Arc<dyn Sink>>,
}

impl ProcessLogs {
    pub fn new(process_id: impl Into<String>, capacity: usize, sink: Option<Arc<dyn Sink>>) -> Self {
        let capacity = capacity.max(1);
        let buffers = Buffers { next_id: 0, capacity, stdout: VecDeque::new(), stderr: VecDeque::new() };
        Self { process_id: process_id.into(), buffers: Mutex::new(buffers), appended: watch::Sender::new(0), sink }
    }

    pub fn process_id(&self) -> &str {
        &self.process_id
    }

    fn lock(&self) -> MutexGuard<'_, Buffers> {
        self.buffers.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn append(&self, stream: Stream, line: impl Into<String>) -> Entry {
        let entry = {
            let mut buffers = self.lock();
            let entry = Entry { id: buffers.next_id, timestamp: Timestamp::now(), stream, line: line.into() };
            buffers.next_id += 1;
            let capacity = buffers.capacity;
            let ring = buffers.ring(stream);
            if ring.len() == capacity {
                ring.pop_front();
            }
            ring.push_back(entry.clone());
            entry
        };
        self.appended.send_replace(entry.id + 1);
        if let Some(sink) = &self.sink {
            sink.append(&self.process_id, &entry);
        }
        entry
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.appended.subscribe()
    }

    pub fn query(&self, query: &Query) -> QueryResult {
        let buffers = self.lock();
        let candidates: Vec<&Entry> = match query.stream {
            StreamFilter::Stdout => buffers.stdout.iter().collect(),
            StreamFilter::Stderr => buffers.stderr.iter().collect(),
            StreamFilter::All => merge_refs(&buffers.stdout, &buffers.stderr),
        };
        let filtered: Vec<Entry> = candidates
            .into_iter()
            .filter(|entry| query.before_id.is_none_or(|before| entry.id < before))
            .filter(|entry| query.from_id.is_none_or(|from| entry.id >= from))
            .filter(|entry| query.contains.as_deref().is_none_or(|needle| entry.line.contains(needle)))
            .cloned()
            .collect();
        let available = filtered.len();
        let limit = if query.lines == 0 { available } else { query.lines.min(available) };
        QueryResult { entries: filtered[available - limit..].to_vec(), available, truncated: available > limit }
    }

    pub fn after(&self, id: u64) -> Vec<Entry> {
        self.lock().merged_from(id.saturating_add(1))
    }

    pub fn from(&self, id: u64) -> Vec<Entry> {
        self.lock().merged_from(id)
    }

    pub fn next_id(&self) -> u64 {
        self.lock().next_id
    }

    pub fn oldest_id(&self) -> Option<u64> {
        let buffers = self.lock();
        [buffers.stdout.front(), buffers.stderr.front()].into_iter().flatten().map(|entry| entry.id).min()
    }

    pub fn count(&self, stream: Stream) -> usize {
        let mut buffers = self.lock();
        buffers.ring(stream).len()
    }

    pub fn len(&self) -> usize {
        let buffers = self.lock();
        buffers.stdout.len() + buffers.stderr.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn clear(&self, filter: StreamFilter) -> usize {
        let mut buffers = self.lock();
        let mut removed = 0;
        if filter.accepts(Stream::Stdout) {
            removed += buffers.stdout.len();
            buffers.stdout.clear();
        }
        if filter.accepts(Stream::Stderr) {
            removed += buffers.stderr.len();
            buffers.stderr.clear();
        }
        removed
    }
}

fn tail_from(ring: &VecDeque<Entry>, first_id: u64) -> Vec<Entry> {
    let start = ring.partition_point(|entry| entry.id < first_id);
    ring.range(start..).cloned().collect()
}

fn merge(a: Vec<Entry>, b: Vec<Entry>) -> Vec<Entry> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    let mut a = a.into_iter().peekable();
    let mut b = b.into_iter().peekable();
    loop {
        let take_a = match (a.peek(), b.peek()) {
            (Some(x), Some(y)) => x.id < y.id,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (None, None) => return out,
        };
        let next = if take_a { a.next() } else { b.next() };
        out.extend(next);
    }
}

fn merge_refs<'a>(a: &'a VecDeque<Entry>, b: &'a VecDeque<Entry>) -> Vec<&'a Entry> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        let take_a = j >= b.len() || (i < a.len() && a[i].id < b[j].id);
        if take_a {
            out.push(&a[i]);
            i += 1;
        } else {
            out.push(&b[j]);
            j += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn logs(capacity: usize) -> ProcessLogs {
        ProcessLogs::new("p", capacity, None)
    }

    fn lines(entries: &[Entry]) -> Vec<&str> {
        entries.iter().map(|entry| entry.line.as_str()).collect()
    }

    #[test]
    fn append_assigns_sequential_ids_and_query_merges_streams() {
        let l = logs(10);
        l.append(Stream::Stdout, "a");
        l.append(Stream::Stderr, "b");
        l.append(Stream::Stdout, "c");
        let result = l.query(&Query::default());
        assert_eq!(lines(&result.entries), ["a", "b", "c"]);
        assert_eq!(result.entries.iter().map(|e| e.id).collect::<Vec<_>>(), [0, 1, 2]);
        assert_eq!(result.available, 3);
        assert!(!result.truncated);
    }

    #[test]
    fn bounded_capacity_evicts_oldest_per_stream() {
        let l = logs(2);
        for line in ["1", "2", "3"] {
            l.append(Stream::Stdout, line);
        }
        l.append(Stream::Stderr, "e");
        assert_eq!(lines(&l.query(&Query::default()).entries), ["2", "3", "e"]);
        assert_eq!(l.oldest_id(), Some(1));
        assert_eq!(l.next_id(), 4);
    }

    #[test]
    fn stream_filtering() {
        let l = logs(10);
        l.append(Stream::Stdout, "out");
        l.append(Stream::Stderr, "err");
        let stderr = l.query(&Query { stream: StreamFilter::Stderr, ..Query::default() });
        assert_eq!(lines(&stderr.entries), ["err"]);
        assert_eq!(l.count(Stream::Stdout), 1);
    }

    #[test]
    fn line_limit_returns_tail() {
        let l = logs(10);
        for n in 0..5 {
            l.append(Stream::Stdout, n.to_string());
        }
        let result = l.query(&Query { lines: 2, ..Query::default() });
        assert_eq!(lines(&result.entries), ["3", "4"]);
        assert_eq!(result.available, 5);
        assert!(result.truncated);
    }

    #[test]
    fn contains_and_id_bounds() {
        let l = logs(10);
        for line in ["ready", "noise", "ready again", "tail"] {
            l.append(Stream::Stdout, line);
        }
        let ready = l.query(&Query { contains: Some("ready".into()), ..Query::default() });
        assert_eq!(lines(&ready.entries), ["ready", "ready again"]);
        let window = l.query(&Query { from_id: Some(1), before_id: Some(3), ..Query::default() });
        assert_eq!(lines(&window.entries), ["noise", "ready again"]);
    }

    #[test]
    fn after_and_from_are_exclusive_and_inclusive() {
        let l = logs(10);
        for line in ["a", "b", "c"] {
            l.append(Stream::Stdout, line);
        }
        l.append(Stream::Stderr, "d");
        assert_eq!(lines(&l.after(1)), ["c", "d"]);
        assert_eq!(lines(&l.from(1)), ["b", "c", "d"]);
        assert!(l.after(3).is_empty());
    }

    #[test]
    fn clear_by_stream() {
        let l = logs(10);
        l.append(Stream::Stdout, "a");
        l.append(Stream::Stderr, "b");
        assert_eq!(l.clear(StreamFilter::Stderr), 1);
        assert_eq!(l.len(), 1);
        assert_eq!(l.clear(StreamFilter::All), 1);
        assert!(l.is_empty());
        assert_eq!(l.next_id(), 2);
    }

    #[test]
    fn long_lines_are_preserved() {
        let l = logs(4);
        let long = "x".repeat(1 << 20);
        l.append(Stream::Stdout, long.clone());
        assert_eq!(l.query(&Query::default()).entries[0].line, long);
    }

    #[tokio::test]
    async fn subscribers_wake_on_append() {
        let l = Arc::new(logs(10));
        let mut rx = l.subscribe();
        let writer = Arc::clone(&l);
        tokio::spawn(async move { writer.append(Stream::Stdout, "hello") });
        rx.changed().await.expect("sender alive");
        assert_eq!(*rx.borrow(), 1);
    }

    struct CountingSink(AtomicUsize);

    impl Sink for CountingSink {
        fn append(&self, _: &str, _: &Entry) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
        fn query(&self, _: &str, _: &Query) -> Result<Vec<Entry>, crate::SinkError> {
            Ok(Vec::new())
        }
        fn delete_process(&self, _: &str) -> Result<(), crate::SinkError> {
            Ok(())
        }
        fn record_instance(&self, _: &crate::InstanceRecord) -> Result<(), crate::SinkError> {
            Ok(())
        }
        fn close(&self) -> Result<(), crate::SinkError> {
            Ok(())
        }
    }

    #[test]
    fn sink_receives_every_append() {
        let sink = Arc::new(CountingSink(AtomicUsize::new(0)));
        let l = ProcessLogs::new("p", 1, Some(sink.clone()));
        for _ in 0..5 {
            l.append(Stream::Stdout, "x");
        }
        assert_eq!(sink.0.load(Ordering::SeqCst), 5);
    }

    #[test]
    fn concurrent_writers_and_readers() {
        let l = Arc::new(logs(100_000));
        let writers: Vec<_> = (0..8)
            .map(|n| {
                let l = Arc::clone(&l);
                std::thread::spawn(move || {
                    for i in 0..1_000 {
                        l.append(if n % 2 == 0 { Stream::Stdout } else { Stream::Stderr }, format!("{n}-{i}"));
                        let _ = l.query(&Query { lines: 5, ..Query::default() });
                    }
                })
            })
            .collect();
        for writer in writers {
            writer.join().expect("writer thread");
        }
        let all = l.query(&Query::default()).entries;
        assert_eq!(all.len(), 8_000);
        assert!(all.windows(2).all(|pair| pair[0].id < pair[1].id));
    }
}
