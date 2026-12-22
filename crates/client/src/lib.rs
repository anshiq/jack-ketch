mod api;
mod error;
mod ndjson;
mod transport;

#[cfg(not(target_family = "wasm"))]
mod native;
#[cfg(target_family = "wasm")]
mod web;

pub use api::{Api, AttachStream, TailStream};
pub use error::ApiError;
pub use transport::{ByteStream, Transport};

#[cfg(not(target_family = "wasm"))]
pub use native::UnixTransport;
#[cfg(target_family = "wasm")]
pub use web::FetchTransport;
