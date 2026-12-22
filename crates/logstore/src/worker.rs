use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub(crate) struct Batcher<T> {
    sender: Mutex<Option<SyncSender<T>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
    dropped: AtomicU64,
}

pub(crate) enum Offer {
    Queued,
    Full,
    Closed,
}

impl<T: Send + 'static> Batcher<T> {
    pub fn spawn(
        name: &str,
        capacity: usize,
        batch: usize,
        interval: Duration,
        mut handle: impl FnMut(Vec<T>) + Send + 'static,
    ) -> std::io::Result<Self> {
        let (sender, receiver) = sync_channel(capacity.max(1));
        let thread =
            std::thread::Builder::new().name(name.to_owned()).spawn(move || run(&receiver, batch.max(1), interval, &mut handle))?;
        Ok(Self { sender: Mutex::new(Some(sender)), thread: Mutex::new(Some(thread)), dropped: AtomicU64::new(0) })
    }

    fn sender(&self) -> MutexGuard<'_, Option<SyncSender<T>>> {
        self.sender.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn offer(&self, item: T) -> Offer {
        let guard = self.sender();
        let Some(sender) = guard.as_ref() else {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return Offer::Closed;
        };
        match sender.try_send(item) {
            Ok(()) => Offer::Queued,
            Err(TrySendError::Full(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                Offer::Full
            }
            Err(TrySendError::Disconnected(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                Offer::Closed
            }
        }
    }

    pub fn send(&self, item: T) -> bool {
        let sender = self.sender().clone();
        sender.is_some_and(|sender| sender.send(item).is_ok())
    }

    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    pub fn is_closed(&self) -> bool {
        self.sender().is_none()
    }

    pub fn close(&self) {
        self.sender().take();
        let thread = self.thread.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take();
        if let Some(thread) = thread {
            let _ = thread.join();
        }
    }
}

impl<T> Drop for Batcher<T> {
    fn drop(&mut self) {
        if let Ok(mut sender) = self.sender.lock() {
            sender.take();
        }
    }
}

fn run<T>(receiver: &Receiver<T>, batch: usize, interval: Duration, handle: &mut impl FnMut(Vec<T>)) {
    let mut pending: Vec<T> = Vec::with_capacity(batch);
    let mut last_flush = Instant::now();
    loop {
        let wait = interval.saturating_sub(last_flush.elapsed());
        match receiver.recv_timeout(wait) {
            Ok(item) => pending.push(item),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if pending.len() >= batch || last_flush.elapsed() >= interval {
            if !pending.is_empty() {
                handle(std::mem::take(&mut pending));
            }
            last_flush = Instant::now();
        }
    }
    if !pending.is_empty() {
        handle(pending);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn batches_by_size_and_flushes_on_close() {
        let seen = Arc::new(Mutex::new(Vec::<Vec<u32>>::new()));
        let sink = Arc::clone(&seen);
        let batcher =
            Batcher::spawn("t", 64, 3, Duration::from_secs(60), move |items| sink.lock().expect("lock").push(items)).expect("spawn");
        for n in 0..7 {
            assert!(matches!(batcher.offer(n), Offer::Queued));
        }
        batcher.close();
        let batches = seen.lock().expect("lock").clone();
        assert_eq!(batches.concat(), (0..7).collect::<Vec<_>>());
        assert!(batches.iter().all(|batch| batch.len() <= 3));
        assert!(matches!(batcher.offer(9), Offer::Closed));
        assert_eq!(batcher.dropped(), 1);
    }

    #[test]
    fn flushes_on_interval() {
        let seen = Arc::new(Mutex::new(Vec::<u32>::new()));
        let sink = Arc::clone(&seen);
        let batcher =
            Batcher::spawn("t", 64, 100, Duration::from_millis(20), move |items| sink.lock().expect("lock").extend(items)).expect("spawn");
        batcher.offer(1);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(*seen.lock().expect("lock"), [1]);
        batcher.close();
    }

    #[test]
    fn full_queue_drops_instead_of_blocking() {
        let gate = Arc::new(Mutex::new(()));
        let held = gate.lock().expect("lock");
        let blocker = Arc::clone(&gate);
        let batcher = Batcher::spawn("t", 2, 1, Duration::from_secs(60), move |_: Vec<u32>| drop(blocker.lock())).expect("spawn");
        let outcomes: Vec<_> = (0..20).map(|n| batcher.offer(n)).collect();
        assert!(outcomes.iter().any(|outcome| matches!(outcome, Offer::Full)));
        assert!(batcher.dropped() > 0);
        drop(held);
        batcher.close();
    }
}
