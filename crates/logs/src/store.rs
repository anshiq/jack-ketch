use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::{ProcessLogs, Sink};

pub struct LogStore {
    capacity: usize,
    sink: Option<Arc<dyn Sink>>,
    processes: Mutex<HashMap<String, Arc<ProcessLogs>>>,
}

impl LogStore {
    pub fn new(capacity: usize, sink: Option<Arc<dyn Sink>>) -> Self {
        Self { capacity, sink, processes: Mutex::new(HashMap::new()) }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Arc<ProcessLogs>>> {
        self.processes.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn sink(&self) -> Option<&Arc<dyn Sink>> {
        self.sink.as_ref()
    }

    pub fn get_or_create(&self, process_id: &str) -> Arc<ProcessLogs> {
        let mut processes = self.lock();
        Arc::clone(
            processes
                .entry(process_id.to_owned())
                .or_insert_with(|| Arc::new(ProcessLogs::new(process_id, self.capacity, self.sink.clone()))),
        )
    }

    pub fn get(&self, process_id: &str) -> Option<Arc<ProcessLogs>> {
        self.lock().get(process_id).cloned()
    }

    pub fn delete(&self, process_id: &str) {
        self.lock().remove(process_id);
        if let Some(sink) = &self.sink {
            let _ = sink.delete_process(process_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Query, Stream};

    #[test]
    fn processes_are_isolated() {
        let store = LogStore::new(10, None);
        store.get_or_create("a").append(Stream::Stdout, "from a");
        store.get_or_create("b").append(Stream::Stdout, "from b");
        let a = store.get("a").expect("a exists").query(&Query::default());
        assert_eq!(a.entries.len(), 1);
        assert_eq!(a.entries[0].line, "from a");
    }

    #[test]
    fn get_or_create_returns_same_buffer() {
        let store = LogStore::new(10, None);
        let first = store.get_or_create("a");
        first.append(Stream::Stdout, "x");
        assert_eq!(store.get_or_create("a").len(), 1);
    }

    #[test]
    fn delete_forgets_process() {
        let store = LogStore::new(10, None);
        store.get_or_create("a");
        store.delete("a");
        assert!(store.get("a").is_none());
    }
}
