use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard};

use tokio::sync::watch;

pub const DEFAULT_TAPE_BYTES: usize = 512 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TapeChunk {
    pub start: u64,
    pub data: Vec<u8>,
    pub skipped: u64,
}

struct Inner {
    bytes: VecDeque<u8>,
    start: u64,
    capacity: usize,
}

pub struct OutputTape {
    inner: Mutex<Inner>,
    end: watch::Sender<u64>,
}

impl OutputTape {
    pub fn new(capacity: usize) -> Self {
        let inner = Inner { bytes: VecDeque::new(), start: 0, capacity: capacity.max(1) };
        Self { inner: Mutex::new(inner), end: watch::Sender::new(0) }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn append(&self, data: &[u8]) {
        let end = {
            let mut inner = self.lock();
            inner.bytes.extend(data);
            let overflow = inner.bytes.len().saturating_sub(inner.capacity);
            if overflow > 0 {
                inner.bytes.drain(..overflow);
                inner.start += overflow as u64;
            }
            inner.start + inner.bytes.len() as u64
        };
        self.end.send_replace(end);
    }

    pub fn end(&self) -> u64 {
        *self.end.borrow()
    }

    pub fn read_from(&self, offset: u64) -> TapeChunk {
        let inner = self.lock();
        let end = inner.start + inner.bytes.len() as u64;
        let from = offset.clamp(inner.start, end);
        let skip = (from - inner.start) as usize;
        TapeChunk { start: from, data: inner.bytes.range(skip..).copied().collect(), skipped: from - offset.min(from) }
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.end.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_from_offsets() {
        let tape = OutputTape::new(16);
        tape.append(b"hello ");
        tape.append(b"world");
        assert_eq!(tape.end(), 11);
        assert_eq!(tape.read_from(6), TapeChunk { start: 6, data: b"world".to_vec(), skipped: 0 });
        assert_eq!(tape.read_from(11).data, b"");
        assert_eq!(tape.read_from(99).start, 11);
    }

    #[test]
    fn evicts_oldest_bytes_and_reports_skipped() {
        let tape = OutputTape::new(4);
        tape.append(b"abcdef");
        assert_eq!(tape.read_from(0), TapeChunk { start: 2, data: b"cdef".to_vec(), skipped: 2 });
        tape.append(b"gh");
        assert_eq!(tape.read_from(3), TapeChunk { start: 4, data: b"efgh".to_vec(), skipped: 1 });
    }

    #[tokio::test]
    async fn subscribers_see_new_end_offsets() {
        let tape = std::sync::Arc::new(OutputTape::new(64));
        let mut rx = tape.subscribe();
        let writer = std::sync::Arc::clone(&tape);
        tokio::spawn(async move { writer.append(b"xyz") });
        rx.changed().await.expect("tape alive");
        assert_eq!(*rx.borrow(), 3);
    }
}
