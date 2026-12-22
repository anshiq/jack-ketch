use std::time::{Duration, Instant};

use bytes::Bytes;
use http::{Request, Uri};
use http_body_util::Empty;
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;

use crate::instance::Instance;
use crate::process::ManagedProcess;
use crate::spec::{CompiledSupervision, HealthSpec};

pub(crate) async fn wait_ready(process: &ManagedProcess, instance: &Instance, supervision: &CompiledSupervision) -> bool {
    if supervision.readiness.is_empty() {
        return !instance.is_done();
    }
    let mut appended = process.logs().subscribe();
    let mut next = instance.entry_from;
    loop {
        for entry in process.logs().from(next) {
            next = entry.id + 1;
            if supervision.is_ready_line(&entry.line) {
                return true;
            }
        }
        tokio::select! {
            changed = appended.changed() => if changed.is_err() { return false },
            () = instance.wait_done() => return false,
        }
    }
}

pub(crate) async fn probe(spec: &HealthSpec) -> (bool, Duration) {
    let started = Instant::now();
    let check = async {
        if let Some(url) = &spec.http {
            return http_ok(url).await;
        }
        if let Some(address) = &spec.tcp {
            return TcpStream::connect(address.as_str()).await.is_ok();
        }
        true
    };
    let ok = tokio::time::timeout(spec.timeout(), check).await.unwrap_or(false);
    (ok, started.elapsed())
}

async fn http_ok(url: &str) -> bool {
    let Ok(uri) = url.parse::<Uri>() else { return false };
    if uri.scheme_str() != Some("http") {
        return false;
    }
    let Some(host) = uri.host() else { return false };
    let port = uri.port_u16().unwrap_or(80);
    let Ok(stream) = TcpStream::connect((host, port)).await else { return false };
    let Ok((mut sender, connection)) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await else { return false };
    tokio::spawn(connection);
    let path = uri.path_and_query().map_or("/", |path| path.as_str());
    let authority = uri.authority().map_or(host, |authority| authority.as_str());
    let Ok(request) = Request::get(path).header(http::header::HOST, authority).body(Empty::<Bytes>::new()) else { return false };
    sender.send_request(request).await.is_ok_and(|response| (200..400).contains(&response.status().as_u16()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn serve_once(status_line: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut buffer = [0u8; 1024];
                let _ = socket.read(&mut buffer).await;
                let _ = socket.write_all(format!("{status_line}\r\ncontent-length: 0\r\n\r\n").as_bytes()).await;
            }
        });
        format!("http://{address}/healthz")
    }

    fn spec(http: Option<String>, tcp: Option<String>) -> HealthSpec {
        HealthSpec { http, tcp, timeout: Some(Duration::from_secs(2)), ..HealthSpec::default() }
    }

    #[tokio::test]
    async fn http_success_and_failure() {
        assert!(probe(&spec(Some(serve_once("HTTP/1.1 204 No Content").await), None)).await.0);
        assert!(!probe(&spec(Some(serve_once("HTTP/1.1 503 Service Unavailable").await), None)).await.0);
        assert!(!probe(&spec(Some("https://127.0.0.1:1/".into()), None)).await.0);
    }

    #[tokio::test]
    async fn tcp_probe() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("addr").to_string();
        assert!(probe(&spec(None, Some(address))).await.0);
        drop(listener);
        assert!(!probe(&spec(None, Some("127.0.0.1:1".into()))).await.0);
    }
}
