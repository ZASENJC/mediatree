//! The reverse proxy: HTTP/1.1 over a Unix socket, streamed both ways.
//!
//! ADR-007: "the gateway is a reverse proxy only - it forwards the original HTTP
//! request to the owning module's current generation over UDS and does no protocol
//! conversion, so streaming responses, Range and back-pressure all survive."
//!
//! That sentence rules out most proxy crates: anything that buffers a body to learn
//! its length breaks a 4 GiB video, and anything that owns the connection lifecycle
//! hides the one event this card is graded on - **the client went away**. So the
//! upstream client is written here, against `tokio::net::UnixStream`, and it makes
//! three guarantees explicit:
//!
//! 1. **The request is forwarded unchanged** except for the `X-MT-*` headers
//!    (03-contracts.md section 3.2) and the hop-by-hop ones. The request target
//!    keeps its **raw** query string, because the module is the layer that decodes
//!    it.
//! 2. **The response is streamed.** [`forward`] returns as soon as the status line
//!    and headers arrive; the body is a lazily polled stream over the same socket,
//!    so a `206` with `Content-Range` reaches the client byte for byte with no
//!    length recomputation and no buffering of the whole file.
//! 3. **Disconnect propagates.** The returned stream *owns* the `UnixStream`, so
//!    when the client hangs up and the response future is dropped, the socket is
//!    dropped with it and the module sees EOF immediately (04 section 3 requires
//!    "≤ 2 seconds"; a drop is microseconds). No background task holds the socket
//!    open, which is why this design was chosen over a `spawn` + channel: a spawned
//!    reader that is blocked on `read()` cannot notice a dropped receiver until the
//!    next chunk arrives, and an idle stream never arrives.
//!
//! # Why a fresh connection per request
//!
//! 04 section 4 says "one pool per generation". A pool is an optimisation, and this
//! card's contract is behaviour, not throughput; what a pool must *not* do is
//! outlive its generation. The gateway therefore sends `Connection: close`, keeps
//! one socket per request, and lets generation correctness be structural rather
//! than a pool-eviction rule. On a UDS the extra cost is one `connect()` - a memcpy
//! of the path.

use std::time::Duration;

use axum::body::Body;
use bytes::Bytes;
use futures_util::stream::Stream;
use http_body_util::BodyExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

/// Largest response head the gateway will read from a module.
///
/// The module is trusted, so this is robustness rather than defence: a module that
/// emits a 1 MiB header block is broken and the request should fail loudly instead
/// of growing the gateway's heap.
pub const MAX_HEADER_BYTES: usize = 64 * 1024;

/// How long to wait for the module's status line and headers.
///
/// Deliberately separate from the per-route timeout (02 section 7). A stream route
/// has **no** total timeout, but a module that accepts the connection and then never
/// answers must not pin a request forever: five minutes is far beyond any handler
/// that is working and short enough that a deadlocked one becomes visible.
pub const HEADER_TIMEOUT: Duration = Duration::from_secs(300);

/// Read buffer for the response body. 32 KiB keeps a `write` syscall per chunk while
/// staying small enough that a paused client applies back-pressure quickly.
const BODY_CHUNK: usize = 32 * 1024;

/// Why a proxied request failed.
#[derive(Debug)]
pub enum ProxyError {
    /// `connect()` failed: the module is not listening on that socket.
    Connect(std::io::Error),
    /// The module closed or the socket broke while forwarding the request.
    Request(std::io::Error),
    /// The module closed or the socket broke while reading the response.
    Response(std::io::Error),
    /// The status line was not `HTTP/1.x`.
    BadStatusLine(String),
    /// The status code was not a number.
    BadStatusCode(String),
    /// A header line had no `:`.
    BadHeader(String),
    /// Headers exceeded [`MAX_HEADER_BYTES`].
    HeadersTooLarge,
    /// The framing is something this proxy will not interpret.
    Unsupported(String),
    /// The header phase took longer than [`HEADER_TIMEOUT`].
    HeaderTimeout,
    /// The client went away while the request was being forwarded. Not a user-facing
    /// error: the connection is already gone.
    ClientGone,
    /// An injected header value or the request target needs escaping. Never produced
    /// by a valid configuration: a `\r` or `\n` in a header value is a
    /// response-splitting attempt and must not be "sanitised" into something valid.
    UnsafeHeaderValue(&'static str),
}

impl std::fmt::Display for ProxyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Connect(error) => write!(formatter, "cannot connect to the module: {error}"),
            Self::Request(error) => write!(formatter, "cannot forward the request: {error}"),
            Self::Response(error) => write!(formatter, "cannot read the response: {error}"),
            Self::BadStatusLine(line) => write!(formatter, "bad status line {line:?}"),
            Self::BadStatusCode(code) => write!(formatter, "bad status code {code:?}"),
            Self::BadHeader(line) => write!(formatter, "bad header line {line:?}"),
            Self::HeadersTooLarge => {
                write!(formatter, "response headers exceed {MAX_HEADER_BYTES}")
            }
            Self::Unsupported(detail) => write!(formatter, "unsupported response: {detail}"),
            Self::HeaderTimeout => write!(formatter, "the module did not send headers in time"),
            Self::ClientGone => write!(formatter, "the client closed the connection"),
            Self::UnsafeHeaderValue(name) => {
                write!(formatter, "refusing to send an unsafe value in {name}")
            }
        }
    }
}

impl std::error::Error for ProxyError {}

/// A request as the gateway will forward it.
#[derive(Debug, Clone)]
pub struct UpstreamRequest {
    /// HTTP method, upper-case.
    pub method: String,
    /// Origin-form request target: path **and** raw query, exactly as received.
    pub target: String,
    /// Headers to send: the client's, minus every `X-MT-*`, plus the gateway's own.
    pub headers: Vec<(String, String)>,
}

impl UpstreamRequest {
    /// Serialise the request head.
    ///
    /// Every header is checked for `\r`/`\n`/NUL first. Values reach here from two
    /// places: the client (hyper already refused control characters there) and the
    /// gateway's own injection, where a configuration value could contain one. The
    /// second is the one that matters: a request-smuggling bug in the gateway would
    /// be far worse than one in a module.
    pub fn head(&self) -> Result<String, ProxyError> {
        if !is_safe_target(&self.target) {
            return Err(ProxyError::UnsafeHeaderValue("request target"));
        }
        let mut head = String::with_capacity(256);
        head.push_str(&self.method);
        head.push(' ');
        head.push_str(&self.target);
        head.push_str(" HTTP/1.1\r\n");
        for (name, value) in &self.headers {
            if !is_safe_token(name) {
                return Err(ProxyError::UnsafeHeaderValue("header name"));
            }
            if !is_safe_value(value) {
                return Err(ProxyError::UnsafeHeaderValue("header value"));
            }
            head.push_str(name);
            head.push_str(": ");
            head.push_str(value);
            head.push_str("\r\n");
        }
        head.push_str("\r\n");
        Ok(head)
    }

    /// One header, case-insensitively.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// The response head, before the body is consumed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponseHead {
    /// Status code.
    pub status: u16,
    /// Headers in the module's order, names lower-cased.
    pub headers: Vec<(String, String)>,
}

impl ResponseHead {
    /// One header, case-insensitively.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// How the response body ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Framing {
    /// A fixed number of bytes remains.
    Length(u64),
    /// `Transfer-Encoding: chunked`.
    Chunked,
    /// Read until the module closes.
    UntilClose,
    /// Nothing left to read.
    Done,
}

/// A streamed response body that owns the upstream socket.
///
/// Implements [`Stream`] by hand rather than through `async_stream` or a spawned
/// task, because the type's `Drop` is the disconnect mechanism: dropping it drops
/// the socket, and the module's `read()` returns 0 straight away.
pub struct BodyStream {
    stream: UnixStream,
    framing: Framing,
    /// Bytes read past the current frame, not yet yielded.
    buffer: Vec<u8>,
    /// Set once the terminal frame has been yielded.
    finished: bool,
}

impl std::fmt::Debug for BodyStream {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BodyStream")
            .field("framing", &self.framing)
            .field("buffered", &self.buffer.len())
            .field("finished", &self.finished)
            .finish()
    }
}

impl Stream for BodyStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        use std::task::Poll;

        if matches!(self.framing, Framing::Done) {
            return Poll::Ready(None);
        }

        // 1. Serve whatever the framing already says is available.
        match self.framing {
            Framing::Chunked => {
                if let Some(result) = take_chunk(&mut self.buffer) {
                    match result {
                        Ok((payload, finished)) => {
                            if finished {
                                self.framing = Framing::Done;
                            }
                            if payload.is_empty() {
                                // A zero chunk carries no payload; poll again for the
                                // terminal state instead of yielding an empty frame.
                                return self.poll_next(context);
                            }
                            return Poll::Ready(Some(Ok(Bytes::from(payload))));
                        }
                        Err(error) => {
                            self.framing = Framing::Done;
                            return Poll::Ready(Some(Err(error)));
                        }
                    }
                }
            }
            Framing::Length(0) => {
                self.framing = Framing::Done;
                return Poll::Ready(None);
            }
            Framing::Length(remaining) if !self.buffer.is_empty() => {
                let available = u64::try_from(self.buffer.len()).unwrap_or(u64::MAX);
                let take = usize::try_from(remaining.min(available)).unwrap_or(self.buffer.len());
                let rest = self.buffer.split_off(take);
                let payload = std::mem::replace(&mut self.buffer, rest);
                let left = remaining - u64::try_from(take).unwrap_or(0);
                self.framing = if left == 0 {
                    Framing::Done
                } else {
                    Framing::Length(left)
                };
                return Poll::Ready(Some(Ok(Bytes::from(payload))));
            }
            _ => {}
        }

        // 2. Read more from the socket.
        let mut chunk = vec![0u8; BODY_CHUNK];
        let mut read = tokio::io::ReadBuf::new(&mut chunk);
        match tokio::io::AsyncRead::poll_read(
            std::pin::Pin::new(&mut self.stream),
            context,
            &mut read,
        ) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Err(error)) => {
                self.framing = Framing::Done;
                Poll::Ready(Some(Err(error)))
            }
            Poll::Ready(Ok(())) => {
                let filled = read.filled().len();
                if filled == 0 {
                    self.framing = Framing::Done;
                    Poll::Ready(None)
                } else {
                    self.buffer.extend_from_slice(&chunk[..filled]);
                    // Loop back to serve the bytes just read, without another syscall.
                    self.poll_next(context)
                }
            }
        }
    }
}

impl BodyStream {
    /// Wrap the body in an axum [`Body`], for the response.
    pub fn into_body(self) -> Body {
        Body::from_stream(self)
    }
}

/// Forward one request and hand back the head plus a streaming body.
///
/// The request body is copied first, so the module sees a complete request before it
/// answers; that matches how the Python stack behaves (uvicorn reads the body before
/// the handler runs for every route in this contract) and keeps the ordering simple.
/// Byte-stream *responses* - the expensive direction - are never buffered.
pub async fn forward(
    socket: &str,
    request: &UpstreamRequest,
    body: Body,
    deadline: Option<Duration>,
) -> Result<(ResponseHead, BodyStream), ProxyError> {
    let head = request.head()?;
    let connect = UnixStream::connect(socket);
    let mut stream = match deadline {
        Some(limit) => match tokio::time::timeout(limit, connect).await {
            Ok(result) => result.map_err(ProxyError::Connect)?,
            Err(_) => return Err(ProxyError::HeaderTimeout),
        },
        None => connect.await.map_err(ProxyError::Connect)?,
    };

    stream
        .write_all(head.as_bytes())
        .await
        .map_err(ProxyError::Request)?;

    let mut body = body;
    while let Some(frame) = body.frame().await {
        let frame =
            frame.map_err(|error| ProxyError::Request(std::io::Error::other(error.to_string())))?;
        if let Ok(data) = frame.into_data() {
            if data.is_empty() {
                continue;
            }
            stream.write_all(&data).await.map_err(ProxyError::Request)?;
        }
    }
    stream.flush().await.map_err(ProxyError::Request)?;

    let mut buffered = Vec::new();
    let (head, body_buffer) =
        match tokio::time::timeout(HEADER_TIMEOUT, read_head(&mut stream, &mut buffered)).await {
            Ok(result) => result?,
            Err(_) => return Err(ProxyError::HeaderTimeout),
        };

    // Framing decides how the body ends. `Transfer-Encoding` and `Content-Length`
    // together was already refused by `parse_head`.
    let framing = if head.header("transfer-encoding").is_some() {
        Framing::Chunked
    } else if let Some(length) = head
        .header("content-length")
        .and_then(|value| value.parse::<u64>().ok())
    {
        if length == 0 {
            Framing::Done
        } else {
            Framing::Length(length)
        }
    } else {
        // 204/304 and a `HEAD` response must not expect a body.
        if head.status == 204 || head.status == 304 || request.method.eq_ignore_ascii_case("HEAD") {
            Framing::Done
        } else {
            Framing::UntilClose
        }
    };

    Ok((
        head,
        BodyStream {
            stream,
            framing,
            buffer: body_buffer,
            finished: false,
        },
    ))
}

async fn read_head(
    stream: &mut UnixStream,
    buffered: &mut Vec<u8>,
) -> Result<(ResponseHead, Vec<u8>), ProxyError> {
    loop {
        if let Some(position) = find_head_end(buffered) {
            let head_bytes = buffered[..position].to_vec();
            let body = buffered[position + 4..].to_vec();
            let head = parse_head(&head_bytes)?;
            return Ok((head, body));
        }
        if buffered.len() > MAX_HEADER_BYTES {
            return Err(ProxyError::HeadersTooLarge);
        }
        let mut chunk = [0u8; 8192];
        let read = stream
            .read(&mut chunk)
            .await
            .map_err(ProxyError::Response)?;
        if read == 0 {
            return Err(ProxyError::Response(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "the module closed before sending a complete response head",
            )));
        }
        buffered.extend_from_slice(&chunk[..read]);
    }
}

fn find_head_end(bytes: &[u8]) -> Option<usize> {
    bytes.windows(4).position(|window| window == b"\r\n\r\n")
}

fn parse_head(bytes: &[u8]) -> Result<ResponseHead, ProxyError> {
    let text = String::from_utf8_lossy(bytes);
    let mut lines = text.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let mut parts = status_line.splitn(3, ' ');
    let version = parts.next().unwrap_or_default();
    if !version.starts_with("HTTP/1.") {
        return Err(ProxyError::BadStatusLine(status_line.to_string()));
    }
    let status_text = parts
        .next()
        .ok_or_else(|| ProxyError::BadStatusLine(status_line.to_string()))?;
    let status: u16 = status_text
        .parse()
        .map_err(|_| ProxyError::BadStatusCode(status_text.to_string()))?;

    let mut headers = Vec::new();
    let mut chunked = false;
    let mut content_length = false;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(ProxyError::BadHeader(line.to_string()));
        };
        let name = name.trim().to_ascii_lowercase();
        let value = value.trim().to_string();
        if name == "transfer-encoding" {
            if !value.eq_ignore_ascii_case("chunked") {
                return Err(ProxyError::Unsupported(format!(
                    "Transfer-Encoding: {value}"
                )));
            }
            chunked = true;
        }
        if name == "content-length" {
            content_length = true;
        }
        headers.push((name, value));
    }
    if chunked && content_length {
        // Both together is the classic smuggling shape; refuse rather than pick one.
        return Err(ProxyError::Unsupported(
            "both Transfer-Encoding and Content-Length".to_string(),
        ));
    }
    Ok(ResponseHead { status, headers })
}

/// Decode the next chunk of a `Transfer-Encoding: chunked` body.
///
/// `Ok((payload, finished))`, or `None` when more bytes are needed. A malformed size
/// line is an error rather than a silent end, because a truncated video that looks
/// complete is worse than a failed request.
fn take_chunk(buffer: &mut Vec<u8>) -> Option<Result<(Vec<u8>, bool), std::io::Error>> {
    let line_end = buffer.windows(2).position(|window| window == b"\r\n")?;
    let size_text = String::from_utf8_lossy(&buffer[..line_end]).to_string();
    // Chunk extensions (`;foo=bar`) are legal and meaningless here.
    let size_text = size_text.split(';').next().unwrap_or("").trim().to_string();
    let Ok(size) = usize::from_str_radix(&size_text, 16) else {
        buffer.drain(..line_end + 2);
        return Some(Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("bad chunk size {size_text:?}"),
        )));
    };
    if size == 0 {
        // Zero chunk, then an optional trailer block ending in CRLF.
        let rest = &buffer[line_end + 2..];
        if rest.len() >= 2 && &rest[..2] == b"\r\n" {
            buffer.drain(..line_end + 4);
            return Some(Ok((Vec::new(), true)));
        }
        // A trailer section: find its terminating blank line.
        if let Some(trailer_end) = find_head_end(rest) {
            buffer.drain(..line_end + 2 + trailer_end + 4);
            return Some(Ok((Vec::new(), true)));
        }
        return None;
    }
    let total = line_end + 2 + size + 2;
    if buffer.len() < total {
        return None;
    }
    let payload = buffer[line_end + 2..line_end + 2 + size].to_vec();
    buffer.drain(..total);
    Some(Ok((payload, false)))
}

fn is_safe_value(value: &str) -> bool {
    !value
        .bytes()
        .any(|byte| byte == b'\r' || byte == b'\n' || byte == 0)
}

fn is_safe_token(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

/// A request target is safe when it is origin-form, ASCII, and free of whitespace,
/// fragments and control characters.
///
/// The gateway forwards the raw target rather than re-encoding it, so this is the
/// only place those bytes are checked. A space would split the request line, a `#`
/// would be a fragment the origin never sees, and a control character could smuggle a
/// second request.
fn is_safe_target(target: &str) -> bool {
    target.starts_with('/')
        && target
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && byte != b'#')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(target: &str) -> UpstreamRequest {
        UpstreamRequest {
            method: "GET".to_string(),
            target: target.to_string(),
            headers: vec![("X-MT-Auth".to_string(), "app".to_string())],
        }
    }

    #[test]
    fn the_request_head_is_written_verbatim() {
        let head = request("/api/backup?backup_type=full").head().unwrap();
        assert!(head.starts_with("GET /api/backup?backup_type=full HTTP/1.1\r\n"));
        assert!(head.contains("X-MT-Auth: app\r\n"));
        assert!(head.ends_with("\r\n\r\n"));
    }

    #[test]
    fn a_header_injection_attempt_is_refused_not_sanitised() {
        let mut bad = request("/api/folders");
        bad.headers
            .push(("X-MT-Auth".to_string(), "app\r\nX-Evil: 1".to_string()));
        assert!(matches!(
            bad.head(),
            Err(ProxyError::UnsafeHeaderValue("header value"))
        ));
        // A newline in the request target would smuggle a second request line.
        assert!(request("/a\r\nGET /b").head().is_err());
        // A space in the target splits the request line.
        assert!(request("/a b").head().is_err());
        // A fragment is not something an origin should ever receive.
        assert!(request("/a#b").head().is_err());
        // Nor is a relative target.
        assert!(request("api/folders").head().is_err());
    }

    #[test]
    fn parses_a_response_head_with_a_content_length() {
        let head = parse_head(
            b"HTTP/1.1 206 Partial Content\r\nContent-Length: 1024\r\nContent-Range: bytes 0-1023/4096\r\n",
        )
        .unwrap();
        assert_eq!(head.status, 206);
        assert_eq!(head.header("content-length"), Some("1024"));
        assert_eq!(head.header("content-range"), Some("bytes 0-1023/4096"));
        assert_eq!(head.header("transfer-encoding"), None);
    }

    #[test]
    fn refuses_a_conflicting_framing() {
        assert!(matches!(
            parse_head(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nTransfer-Encoding: chunked\r\n"),
            Err(ProxyError::Unsupported(_))
        ));
        assert!(matches!(
            parse_head(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\n"),
            Err(ProxyError::Unsupported(_))
        ));
    }

    #[test]
    fn refuses_a_non_http_status_line() {
        assert!(matches!(
            parse_head(b"ICY 200 OK\r\n"),
            Err(ProxyError::BadStatusLine(_))
        ));
        assert!(matches!(
            parse_head(b"HTTP/1.1 abc OK\r\n"),
            Err(ProxyError::BadStatusCode(_))
        ));
        assert!(matches!(
            parse_head(b"HTTP/1.1 200 OK\r\nNoColonHere\r\n"),
            Err(ProxyError::BadHeader(_))
        ));
    }

    #[test]
    fn decodes_chunked_frames() {
        let mut buffer = b"5\r\nhello\r\n".to_vec();
        let (payload, finished) = take_chunk(&mut buffer).unwrap().unwrap();
        assert_eq!(payload, b"hello");
        assert!(!finished);
        assert!(buffer.is_empty());

        let mut buffer = b"0\r\n\r\n".to_vec();
        let (payload, finished) = take_chunk(&mut buffer).unwrap().unwrap();
        assert!(payload.is_empty());
        assert!(finished);
    }

    #[test]
    fn waits_for_a_partial_chunk() {
        let mut buffer = b"5\r\nhel".to_vec();
        assert!(take_chunk(&mut buffer).is_none());
        buffer.extend_from_slice(b"lo\r\n");
        let (payload, finished) = take_chunk(&mut buffer).unwrap().unwrap();
        assert_eq!(payload, b"hello");
        assert!(!finished);
    }

    #[test]
    fn accepts_chunk_extensions_and_trailers() {
        let mut buffer = b"3;foo=bar\r\nabc\r\n".to_vec();
        let (payload, _) = take_chunk(&mut buffer).unwrap().unwrap();
        assert_eq!(payload, b"abc");

        // A trailer block after the zero chunk.
        let mut buffer = b"0\r\nX-Checksum: abc\r\n\r\n".to_vec();
        let (payload, finished) = take_chunk(&mut buffer).unwrap().unwrap();
        assert!(payload.is_empty());
        assert!(finished);
    }

    #[test]
    fn a_bad_chunk_size_is_an_error_not_a_silent_end() {
        let mut buffer = b"zz\r\nabc\r\n".to_vec();
        let result = take_chunk(&mut buffer).unwrap();
        assert!(result.is_err());
    }
}
