use bytes::Bytes;
use futures::future::LocalBoxFuture;
use futures::stream::LocalBoxStream;

use crate::ApiError;

pub type ByteStream = LocalBoxStream<'static, Result<Bytes, ApiError>>;

pub trait Transport {
    fn unary(&self, method: &'static str, body: Vec<u8>) -> LocalBoxFuture<'static, Result<Bytes, ApiError>>;

    fn stream(&self, method: &'static str, body: Vec<u8>) -> LocalBoxFuture<'static, Result<ByteStream, ApiError>>;
}
