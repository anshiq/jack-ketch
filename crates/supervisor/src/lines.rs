pub(crate) const MAX_PENDING_LINE: usize = 256 * 1024;

#[derive(Default)]
pub(crate) struct LineSplitter {
    pending: Vec<u8>,
}

impl LineSplitter {
    pub fn push(&mut self, chunk: &[u8], mut emit: impl FnMut(String)) {
        for &byte in chunk {
            if byte == b'\n' {
                emit(take_line(&mut self.pending));
                continue;
            }
            self.pending.push(byte);
            if self.pending.len() >= MAX_PENDING_LINE {
                emit(take_line(&mut self.pending));
            }
        }
    }

    pub fn finish(&mut self, mut emit: impl FnMut(String)) {
        if !self.pending.is_empty() {
            emit(take_line(&mut self.pending));
        }
    }
}

fn take_line(pending: &mut Vec<u8>) -> String {
    let mut bytes = std::mem::take(pending);
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(err) => String::from_utf8_lossy(err.as_bytes()).into_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(chunks: &[&[u8]]) -> Vec<String> {
        let mut splitter = LineSplitter::default();
        let mut out = Vec::new();
        for chunk in chunks {
            splitter.push(chunk, |line| out.push(line));
        }
        splitter.finish(|line| out.push(line));
        out
    }

    #[test]
    fn joins_fragments_across_chunks() {
        assert_eq!(split(&[b"hel", b"lo\nwor", b"ld\n"]), ["hello", "world"]);
    }

    #[test]
    fn strips_carriage_returns_and_flushes_tail() {
        assert_eq!(split(&[b"a\r\nb\r\npartial"]), ["a", "b", "partial"]);
    }

    #[test]
    fn keeps_empty_lines() {
        assert_eq!(split(&[b"a\n\nb\n"]), ["a", "", "b"]);
    }

    #[test]
    fn oversized_lines_are_chunked() {
        let big = vec![b'x'; MAX_PENDING_LINE + 10];
        let out = split(&[&big, b"\n"]);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].len(), MAX_PENDING_LINE);
        assert_eq!(out[1].len(), 10);
    }

    #[test]
    fn invalid_utf8_is_replaced() {
        assert_eq!(split(&[b"ok \xff end\n"]), ["ok \u{fffd} end"]);
    }
}
