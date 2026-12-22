use std::path::{Path, PathBuf};
use std::sync::Arc;

use bytes::Bytes;
use futures::channel::{mpsc, oneshot};
use futures::future::{FutureExt, LocalBoxFuture};
use futures::{SinkExt, StreamExt};
use http::header::{CONTENT_TYPE, HOST};
use http::{Request, Response};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;

use tokio::runtime::Runtime;

use crate::{ApiError, ByteStream, Transport};

const STREAM_BUFFER: usize = 64;

pub struct UnixTransport {
    socket: Arc<PathBuf>,
    runtime: Arc<Runtime>,
}

impl UnixTransport {
    pub fn new(socket: impl Into<PathBuf>) -> Result<Self, ApiError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("jk-client-io")
            .enable_all()
            .build()
            .map_err(|err| ApiError::transport("runtime", err))?;
        Ok(Self { socket: Arc::new(socket.into()), runtime: Arc::new(runtime) })
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }
}

impl Transport for UnixTransport {
    fn unary(&self, method: &'static str, body: Vec<u8>) -> LocalBoxFuture<'static, Result<Bytes, ApiError>> {
        let socket = Arc::clone(&self.socket);
        let task = self.runtime.spawn(async move {
            let response = send(&socket, method, body).await?;
            let collected = response.into_body().collect().await.map_err(|err| ApiError::transport(method, err))?;
            Ok(collected.to_bytes())
        });
        async move { task.await.map_err(|err| ApiError::transport(method, err))? }.boxed_local()
    }

    fn stream(&self, method: &'static str, body: Vec<u8>) -> LocalBoxFuture<'static, Result<ByteStream, ApiError>> {
        let socket = Arc::clone(&self.socket);
        let (opened_tx, opened_rx) = oneshot::channel::<Result<(), ApiError>>();
        let (mut frames_tx, frames_rx) = mpsc::channel::<Result<Bytes, ApiError>>(STREAM_BUFFER);
        self.runtime.spawn(async move {
            let mut body = match send(&socket, method, body).await {
                Ok(response) => {
                    if opened_tx.send(Ok(())).is_err() {
                        return;
                    }
                    response.into_body()
                }
                Err(err) => {
                    let _ = opened_tx.send(Err(err));
                    return;
                }
            };
            while let Some(frame) = body.frame().await {
                let item = match frame {
                    Ok(frame) => match frame.into_data() {
                        Ok(data) => Ok(data),
                        Err(_) => continue,
                    },
                    Err(err) => Err(ApiError::transport(method, err)),
                };
                let failed = item.is_err();
                if frames_tx.send(item).await.is_err() || failed {
                    return;
                }
            }
        });
        async move {
            opened_rx.await.map_err(|_| ApiError::transport(method, "connection task ended before the stream opened"))??;
            Ok(frames_rx.boxed_local())
        }
        .boxed_local()
    }
}

async fn send(socket: &Path, method: &'static str, body: Vec<u8>) -> Result<Response<Incoming>, ApiError> {
    let stream = jk_ipc::connect(socket)
        .await
        .map_err(|err| ApiError::Unreachable { target: socket.display().to_string(), reason: err.to_string() })?;
    let (mut sender, connection) =
        hyper::client::conn::http1::handshake(TokioIo::new(stream)).await.map_err(|err| ApiError::transport(method, err))?;
    tokio::spawn(connection);
    let request = Request::post(format!("/{method}"))
        .header(HOST, "localhost")
        .header(CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(body)))
        .map_err(|err| ApiError::transport(method, err))?;
    let response = sender.send_request(request).await.map_err(|err| ApiError::transport(method, err))?;
    if response.status().is_success() {
        return Ok(response);
    }
    let status = response.status().as_u16();
    let body = response.into_body().collect().await.map(|body| body.to_bytes()).unwrap_or_default();
    Err(ApiError::Status { method: method.to_owned(), status, body: String::from_utf8_lossy(&body).trim().to_owned() })
}
