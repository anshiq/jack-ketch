use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use jk_events::{Bus, EventKind};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::broadcast::error::RecvError;
use tokio::task::JoinHandle;

#[derive(Debug)]
pub struct Metrics {
    started: Instant,
    crashes: AtomicU64,
    restarts: AtomicU64,
}

impl Default for Metrics {
    fn default() -> Self {
        Self { started: Instant::now(), crashes: AtomicU64::new(0), restarts: AtomicU64::new(0) }
    }
}

impl Metrics {
    pub fn crashes(&self) -> u64 {
        self.crashes.load(Ordering::Relaxed)
    }

    pub fn restarts(&self) -> u64 {
        self.restarts.load(Ordering::Relaxed)
    }

    pub fn render(&self) -> String {
        format!(
            "# HELP jack_ketch_crashes_total Total process.crashed events recorded.\n# TYPE jack_ketch_crashes_total counter\njack_ketch_crashes_total {}\n# HELP jack_ketch_restarts_total Total process.restarted events recorded.\n# TYPE jack_ketch_restarts_total counter\njack_ketch_restarts_total {}\n# HELP jack_ketch_uptime_seconds Seconds since the runtime started.\n# TYPE jack_ketch_uptime_seconds gauge\njack_ketch_uptime_seconds {}\n",
            self.crashes(),
            self.restarts(),
            self.started.elapsed().as_secs()
        )
    }
}

pub struct MetricsEndpoint {
    pub metrics: Arc<Metrics>,
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for MetricsEndpoint {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

async fn respond(mut stream: tokio::net::TcpStream, metrics: Arc<Metrics>) {
    let mut buffer = [0u8; 2048];
    let Ok(read) = stream.read(&mut buffer).await else { return };
    let request = String::from_utf8_lossy(&buffer[..read]);
    let path = request.split_whitespace().nth(1).unwrap_or_default();
    let response = if path == "/metrics" {
        let body = metrics.render();
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain; version=0.0.4; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    } else {
        "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: 19\r\nConnection: close\r\n\r\n404 page not found\n".to_owned()
    };
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

pub fn serve(address: &str, bus: &Bus) -> std::io::Result<MetricsEndpoint> {
    let listener = std::net::TcpListener::bind(address)?;
    listener.set_nonblocking(true)?;
    let listener = TcpListener::from_std(listener)?;
    let metrics = Arc::new(Metrics::default());
    let counter = Arc::clone(&metrics);
    let mut events = bus.subscribe();
    let count = tokio::spawn(async move {
        loop {
            match events.recv().await {
                Ok(event) if event.kind == EventKind::Crashed => {
                    counter.crashes.fetch_add(1, Ordering::Relaxed);
                }
                Ok(event) if event.kind == EventKind::Restarted => {
                    counter.restarts.fetch_add(1, Ordering::Relaxed);
                }
                Ok(_) | Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return,
            }
        }
    });
    let served = Arc::clone(&metrics);
    let accept = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(respond(stream, Arc::clone(&served)));
        }
    });
    Ok(MetricsEndpoint { metrics, tasks: vec![count, accept] })
}
