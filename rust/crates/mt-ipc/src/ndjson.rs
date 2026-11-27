//! NDJSON framing for internal event streams.
//!
//! 03-contracts.md section 3.4 lists `/internal/events/subscribe` as a long-lived
//! NDJSON stream. Two decisions here are security-relevant:
//!
//! * **The reader caps the line length.** An event stream is a stream: a peer that
//!   never sends a newline would otherwise grow the reader's buffer until the process
//!   dies. [`MAX_LINE_BYTES`] is generous for one event and finite.
//! * **The writer refuses embedded newlines.** A payload containing `\n` would emit
//!   two "lines", the second of which the reader would parse as a separate event. The
//!   check is on the serialized JSON, where a literal newline can only appear if the
//!   caller handed in already-serialized text rather than a `Value`.

use std::io::{self, BufRead, Read, Write};

use crate::socket::IpcError;

/// Largest UTF-8 payload in bytes, excluding LF or CRLF framing.
pub const MAX_LINE_BYTES: usize = 1024 * 1024;

/// Line-oriented reader over any buffered reader.
///
/// Yields `Result<String, IpcError>` so the caller can distinguish "stream ended"
/// (`None`) from "the peer sent garbage" (`Some(Err(..))`).
pub struct NdjsonReader<R: BufRead> {
    inner: R,
    failed: bool,
}

impl<R: BufRead> NdjsonReader<R> {
    /// Wrap a reader.
    pub fn new(inner: R) -> Self {
        Self {
            inner,
            failed: false,
        }
    }

    /// Read the next non-empty line.
    ///
    /// Blank lines are skipped rather than returned: a keep-alive newline between
    /// events is harmless, and turning it into a parse error would make the stream
    /// brittle against a peer that flushes with an extra `\n`.
    /// An oversized frame ends the stream so its unread suffix cannot become an event.
    pub fn next_line(&mut self) -> Option<Result<String, IpcError>> {
        self.next_with_limit(MAX_LINE_BYTES)
    }

    fn next_with_limit(&mut self, limit: usize) -> Option<Result<String, IpcError>> {
        if self.failed {
            return None;
        }
        let mut bytes = Vec::new();
        loop {
            // Take wraps the buffered reader *before* read_until can append a chunk.
            let mut frame = (&mut self.inner).take(limit as u64 + 1);
            match frame.read_until(b'\n', &mut bytes) {
                Ok(0) => return None,
                Ok(_) => {}
                Err(error) => {
                    self.failed = true;
                    return Some(Err(error.into()));
                }
            }
            if bytes.len() == limit + 1 && bytes.last() == Some(&b'\r') {
                // Only a pending CR can make a lookahead necessary. Every other
                // excess payload byte is rejected even if the peer stays open.
                // read_exact retries Interrupted and fetches at most one byte.
                let mut next = [0];
                match self.inner.read_exact(&mut next) {
                    Ok(()) if next == *b"\n" => {
                        bytes.pop();
                    }
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {}
                    Err(error) => {
                        self.failed = true;
                        return Some(Err(error.into()));
                    }
                }
            } else if bytes.last() == Some(&b'\n') {
                bytes.pop();
                if bytes.last() == Some(&b'\r') {
                    bytes.pop();
                }
            }
            if bytes.len() > limit {
                self.failed = true;
                return Some(Err(IpcError::TooLarge {
                    what: "NDJSON line",
                    limit,
                }));
            }
            // Preserve the previous handling of trailing carriage returns inside budget.
            while bytes.last() == Some(&b'\r') {
                bytes.pop();
            }
            if !bytes.is_empty() {
                return Some(
                    String::from_utf8(bytes)
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e).into()),
                );
            }
        }
    }
}

/// Line-oriented writer.
pub struct NdjsonWriter<W: Write> {
    inner: W,
}

impl<W: Write> NdjsonWriter<W> {
    /// Wrap a writer.
    pub fn new(inner: W) -> Self {
        Self { inner }
    }

    /// Write one line. The payload must not contain a newline.
    pub fn write_line(&mut self, payload: &str) -> Result<(), IpcError> {
        if payload.len() > MAX_LINE_BYTES {
            return Err(IpcError::TooLarge {
                what: "NDJSON line",
                limit: MAX_LINE_BYTES,
            });
        }
        if payload.contains(['\n', '\r']) {
            return Err(IpcError::Malformed(
                "an NDJSON payload must not contain a newline".to_string(),
            ));
        }
        self.inner
            .write_all(payload.as_bytes())
            .map_err(IpcError::Io)?;
        self.inner.write_all(b"\n").map_err(IpcError::Io)?;
        // Flush per line: a subscriber waiting on a long-poll must see the event as
        // soon as it is published, not when the buffer fills.
        self.inner.flush().map_err(IpcError::Io)
    }

    /// Give the inner writer back.
    pub fn into_inner(self) -> W {
        self.inner
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn reads_lines_and_skips_blanks() {
        let input = b"{\"a\":1}\n\n{\"b\":2}\r\n";
        let mut reader = NdjsonReader::new(Cursor::new(&input[..]));
        assert_eq!(reader.next_line().unwrap().unwrap(), "{\"a\":1}");
        assert_eq!(reader.next_line().unwrap().unwrap(), "{\"b\":2}");
        assert!(reader.next_line().is_none());
    }

    #[test]
    fn maximum_writer_payload_round_trips_with_lf_or_crlf() {
        let text = "é".repeat(MAX_LINE_BYTES / 2);
        let mut writer = NdjsonWriter::new(Vec::new());
        writer.write_line(&text).unwrap();
        let mut wire = writer.into_inner();
        for crlf in [false, true] {
            if crlf {
                wire.insert(MAX_LINE_BYTES, b'\r');
            }
            let mut reader =
                NdjsonReader::new(std::io::BufReader::with_capacity(31, wire.as_slice()));
            assert_eq!(reader.next_line().unwrap().unwrap(), text);
        }
    }

    #[test]
    fn an_overlong_line_is_an_error_not_a_growing_buffer() {
        let long = "x".repeat(MAX_LINE_BYTES + 10);
        let mut reader = NdjsonReader::new(Cursor::new(long.into_bytes()));
        match reader.next_line().unwrap().unwrap_err() {
            IpcError::TooLarge { limit, .. } => assert_eq!(limit, MAX_LINE_BYTES),
            other => panic!("expected TooLarge, got {other:?}"),
        }
    }

    #[test]
    fn stops_at_the_first_excess_byte_and_discards_the_stream() {
        let mut input = Cursor::new(b"abcdef\nnext\n");
        let mut reader = NdjsonReader::new(&mut input);
        assert!(matches!(
            reader.next_with_limit(3),
            Some(Err(IpcError::TooLarge { limit: 3, .. }))
        ));
        assert!(reader.next_with_limit(3).is_none());
        assert_eq!(input.position(), 4);
    }

    #[test]
    fn bounded_crlf_lookahead_and_unterminated_last_frame() {
        for (bytes, value) in [
            (b"abc\r\n".as_slice(), "abc"),
            (b"abc", "abc"),
            (b"abc\n", "abc"),
        ] {
            let mut reader = NdjsonReader::new(std::io::BufReader::with_capacity(1, bytes));
            assert_eq!(reader.next_with_limit(3).unwrap().unwrap(), value);
            assert!(reader.next_with_limit(3).is_none());
        }
        let mut reader = NdjsonReader::new(Cursor::new(b"abc\rX"));
        assert!(matches!(
            reader.next_with_limit(3),
            Some(Err(IpcError::TooLarge { .. }))
        ));
        let mut writer = NdjsonWriter::new(Vec::new());
        assert!(matches!(
            writer.write_line(&"x".repeat(MAX_LINE_BYTES + 1)),
            Err(IpcError::TooLarge { .. })
        ));
        assert!(writer.into_inner().is_empty());
    }

    #[test]
    fn the_writer_refuses_an_embedded_newline() {
        // The attack this prevents: a string field containing "\n{\"type\":\"x\"}"
        // would be read back as two events.
        let mut writer = NdjsonWriter::new(Vec::new());
        assert!(matches!(
            writer.write_line("{\"a\":\n1}").unwrap_err(),
            IpcError::Malformed(_)
        ));
        assert!(matches!(
            writer.write_line("{\"a\":\r1}").unwrap_err(),
            IpcError::Malformed(_)
        ));
    }

    #[test]
    fn round_trip_through_the_writer_and_reader() {
        let mut buffer = Vec::new();
        {
            let mut writer = NdjsonWriter::new(&mut buffer);
            writer.write_line("{\"type\":\"scan.completed\"}").unwrap();
            writer
                .write_line("{\"type\":\"metadata.applied\"}")
                .unwrap();
        }
        let mut reader = NdjsonReader::new(Cursor::new(buffer));
        assert_eq!(
            reader.next_line().unwrap().unwrap(),
            "{\"type\":\"scan.completed\"}"
        );
        assert_eq!(
            reader.next_line().unwrap().unwrap(),
            "{\"type\":\"metadata.applied\"}"
        );
        assert!(reader.next_line().is_none());
    }
}
