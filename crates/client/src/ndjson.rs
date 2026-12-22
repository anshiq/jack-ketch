use futures::stream::{self, LocalBoxStream, StreamExt};
use serde_json::Value;

use crate::{ApiError, ByteStream};

struct Reader {
    source: ByteStream,
    buffer: Vec<u8>,
    finished: bool,
}

pub fn values(source: ByteStream) -> LocalBoxStream<'static, Result<Value, ApiError>> {
    let reader = Reader { source, buffer: Vec::new(), finished: false };
    stream::unfold(reader, |mut reader| async move {
        let item = reader.next().await?;
        Some((item, reader))
    })
    .boxed_local()
}

impl Reader {
    async fn next(&mut self) -> Option<Result<Value, ApiError>> {
        loop {
            if let Some(end) = self.buffer.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = self.buffer.drain(..=end).collect();
                if let Some(value) = parse(&line) {
                    return Some(value);
                }
                continue;
            }
            if self.finished {
                let rest = std::mem::take(&mut self.buffer);
                return parse(&rest);
            }
            match self.source.next().await {
                Some(Ok(chunk)) => self.buffer.extend_from_slice(&chunk),
                Some(Err(err)) => {
                    self.buffer.clear();
                    self.finished = true;
                    return Some(Err(err));
                }
                None => self.finished = true,
            }
        }
    }
}

fn parse(line: &[u8]) -> Option<Result<Value, ApiError>> {
    let trimmed = line.trim_ascii();
    if trimmed.is_empty() {
        return None;
    }
    Some(serde_json::from_slice(trimmed).map_err(|err| ApiError::decode("stream message", err)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use futures::executor::block_on;
    use serde_json::json;

    fn collect(chunks: Vec<Result<&'static str, ApiError>>) -> Vec<Result<Value, ApiError>> {
        let source = stream::iter(chunks.into_iter().map(|chunk| chunk.map(|text| Bytes::from_static(text.as_bytes())))).boxed_local();
        block_on(values(source).collect())
    }

    #[test]
    fn splits_across_chunks() {
        let out = collect(vec![Ok("{\"a\":"), Ok("1}\n{\"b\""), Ok(":2}\n")]);
        assert_eq!(out, vec![Ok(json!({"a": 1})), Ok(json!({"b": 2}))]);
    }

    #[test]
    fn many_per_chunk_and_blank_lines() {
        let out = collect(vec![Ok("{\"a\":1}\n\n  \r\n{\"b\":2}\r\n")]);
        assert_eq!(out, vec![Ok(json!({"a": 1})), Ok(json!({"b": 2}))]);
    }

    #[test]
    fn trailing_value_without_newline() {
        assert_eq!(collect(vec![Ok("{\"a\":1}")]), vec![Ok(json!({"a": 1}))]);
    }

    #[test]
    fn source_error_ends_stream() {
        let failure = ApiError::transport("tail", "reset");
        let out = collect(vec![Ok("{\"a\":1}\n{\"partial"), Err(failure.clone()), Ok("{\"never\":1}\n")]);
        assert_eq!(out, vec![Ok(json!({"a": 1})), Err(failure)]);
    }

    #[test]
    fn malformed_line_is_reported_and_reading_continues() {
        let out = collect(vec![Ok("nope\n{\"a\":1}\n")]);
        assert!(matches!(out[0], Err(ApiError::Decode { .. })));
        assert_eq!(out[1], Ok(json!({"a": 1})));
    }
}
