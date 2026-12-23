//! The reverse proxy: HTTP/1.1 over a Unix socket, streamed both ways.
//!
//! ADR-007: "the gateway is a reverse proxy only - it forwards the original HTTP
//! request to the owning module's current generation over UDS and does no protocol
//! conversion, so streaming responses, Range and back-pressure all survive."
//!
//! The gateway owns each hop's framing and preserves the raw target, payload and Range
//! semantics. A capped reader yields partial chunks and reports early EOF. The response
//! owns a cancellable, one-slot socket reader; downstream cancellation drops the UDS.
//! The contract timeout is a single absolute deadline shared by connection, upload,
//! final response headers and body delivery. Zero means no deadline on any phase.

mod body;
mod upload;

use axum::{body::Body, http::HeaderValue};
pub use body::BodyStream;
use body::{Decoder, Framing};
use std::{future::Future, time::Duration};
use tokio::io::{AsyncRead, AsyncWriteExt, BufReader};
use tokio::net::{unix::OwnedReadHalf, UnixStream};
use tokio::time::Instant;

/// Largest response head the gateway will read from a module.
///
/// The module is trusted, so this is robustness rather than defence: a module that
/// emits a 1 MiB header block is broken and the request should fail loudly instead
/// of growing the gateway's heap.
pub const MAX_HEADER_BYTES: usize = 64 * 1024;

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
    /// No response head before the absolute route deadline.
    HeaderTimeout,
    /// The client went away or stopped sending while the request was being forwarded.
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
            Self::BadStatusLine(_) => formatter.write_str("invalid upstream status line"),
            Self::BadStatusCode(_) => formatter.write_str("invalid upstream status code"),
            Self::BadHeader(_) => formatter.write_str("invalid upstream header"),
            Self::HeadersTooLarge => {
                write!(formatter, "response headers exceed {MAX_HEADER_BYTES}")
            }
            Self::Unsupported(detail) => write!(formatter, "unsupported response: {detail}"),
            Self::HeaderTimeout => write!(formatter, "the module did not send headers in time"),
            Self::ClientGone => write!(formatter, "the client did not finish the request"),
            Self::UnsafeHeaderValue(name) => {
                write!(formatter, "refusing to send an unsafe value in {name}")
            }
        }
    }
}

impl std::error::Error for ProxyError {}

/// A request as the gateway will forward it.
#[derive(Debug, Clone)]
pub struct UpstreamRequest<V = String> {
    /// HTTP method, upper-case.
    pub method: String,
    /// Origin-form request target: path **and** raw query, exactly as received.
    pub target: String,
    /// Headers to send: the client's, minus every `X-MT-*`, plus the gateway's own.
    pub headers: Vec<(String, V)>,
}

impl UpstreamRequest {
    /// Serialize a request built from text header values.
    pub fn head(&self) -> Result<String, ProxyError> {
        String::from_utf8(self.wire_head()?)
            .map_err(|_| ProxyError::UnsafeHeaderValue("header value"))
    }
}

impl<V: AsRef<[u8]>> UpstreamRequest<V> {
    /// Header values on the HTTP wire are octets; entity tags, in particular, can
    /// legitimately contain non-UTF-8 bytes. Never reinterpret an opaque validator.
    fn wire_head(&self) -> Result<Vec<u8>, ProxyError> {
        if !is_safe_token(&self.method) {
            return Err(ProxyError::UnsafeHeaderValue("method"));
        }
        if !is_safe_target(&self.target) {
            return Err(ProxyError::UnsafeHeaderValue("request target"));
        }
        let mut head = format!("{} {} HTTP/1.1\r\n", self.method, self.target).into_bytes();
        for (name, value) in &self.headers {
            if !is_safe_token(name) {
                return Err(ProxyError::UnsafeHeaderValue("header name"));
            }
            let value = value.as_ref();
            if !value
                .iter()
                .all(|&b| b == b'\t' || (b >= b' ' && b != 0x7f))
            {
                return Err(ProxyError::UnsafeHeaderValue("header value"));
            }
            head.extend_from_slice(name.as_bytes());
            head.extend_from_slice(b": ");
            head.extend_from_slice(value);
            head.extend_from_slice(b"\r\n");
        }
        head.extend_from_slice(b"\r\n");
        Ok(head)
    }

    /// One text-valued header, case-insensitively.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .and_then(|(_, value)| std::str::from_utf8(value.as_ref()).ok())
    }
}

/// The response head, before the body is consumed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponseHead {
    /// Status code.
    pub status: u16,
    /// Headers in the module's order, names lower-cased.
    pub headers: Vec<(String, HeaderValue)>,
}

impl ResponseHead {
    /// One header, case-insensitively.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .and_then(|(_, value)| value.to_str().ok())
    }
}

async fn until<F: Future>(deadline: Option<Instant>, work: F) -> Result<F::Output, ProxyError> {
    if deadline.is_some_and(|end| Instant::now() >= end) {
        return Err(ProxyError::HeaderTimeout);
    }
    match deadline {
        Some(end) => tokio::select! { biased;
            () = tokio::time::sleep_until(end) => Err(ProxyError::HeaderTimeout),
            value = work => if Instant::now() < end { Ok(value) } else { Err(ProxyError::HeaderTimeout) },
        },
        None => Ok(work.await),
    }
}

/// Forward one raw target. Upload and final-head reads may proceed concurrently, so a
/// module can answer early. An incomplete response owns its transfer. Once a successful
/// response is complete, only the actual request upload can continue under the same deadline.
pub async fn forward(
    socket: &str,
    request: &UpstreamRequest,
    body: Body,
    limit: Option<Duration>,
) -> Result<(ResponseHead, BodyStream), ProxyError> {
    forward_wire(socket, request, body, limit, None).await
}

pub(crate) async fn forward_wire<V: AsRef<[u8]> + Clone + From<String>>(
    socket: &str,
    request: &UpstreamRequest<V>,
    body: Body,
    limit: Option<Duration>,
    downstream: Option<crate::connection::ConnectionClosed>,
) -> Result<(ResponseHead, BodyStream), ProxyError> {
    let deadline = limit
        .filter(|d| !d.is_zero())
        .map(|d| {
            Instant::now()
                .checked_add(d)
                .ok_or(ProxyError::HeaderTimeout)
        })
        .transpose()?;
    until(deadline, async {
        let (head, length) = upload::prepare(request, &body)?;
        let stream = UnixStream::connect(socket)
            .await
            .map_err(ProxyError::Connect)?;
        let (read, mut write) = stream.into_split();
        let mut reader = BufReader::with_capacity(body::READ_BYTES, read);
        write.write_all(&head).await.map_err(ProxyError::Request)?;
        let upload = upload::send(write, body, length, downstream);
        let (mut head, pending) = response_or_upload(&mut reader, upload, length).await?;
        let framing =
            if request.method.eq_ignore_ascii_case("HEAD") || matches!(head.status, 204 | 304) {
                Framing::Done
            } else if head.header("transfer-encoding").is_some() {
                Framing::ChunkSize
            } else {
                content_length(&head.headers)?.map_or(Framing::UntilClose, Framing::Length)
            };
        crate::headers::remove_hop_headers(&mut head.headers);
        Ok((
            head,
            BodyStream::start(Decoder::new(reader, framing), pending, deadline),
        ))
    })
    .await?
}

/// A final response can arrive while the application still consumes the request.
/// Keep a pending successful upload independent of the response framing.
async fn response_or_upload(
    reader: &mut BufReader<OwnedReadHalf>,
    mut upload: upload::Pending,
    length: Option<u64>,
) -> Result<(ResponseHead, Option<upload::Pending>), ProxyError> {
    let head = {
        let response = read_head(reader);
        tokio::pin!(response);
        tokio::select! { biased;
            result = &mut response => result?,
            sent = &mut upload => { sent.map_err(upload_failed)?; return Ok((response.await?,None)); }
        }
    };
    if head.status >= 300 || length == Some(0) {
        return Ok((head, None));
    }
    Ok((head, Some(upload)))
}

fn upload_failed(error: std::io::Error) -> ProxyError {
    match error.kind() {
        std::io::ErrorKind::ConnectionAborted => ProxyError::ClientGone,
        _ => ProxyError::Request(error),
    }
}

async fn read_head<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
) -> Result<ResponseHead, ProxyError> {
    let mut budget = MAX_HEADER_BYTES;
    loop {
        let mut bytes = Vec::new();
        loop {
            let line = body::line(reader, budget)
                .await
                .map_err(ProxyError::Response)?;
            budget -= line.len() + 2;
            if line.is_empty() {
                break;
            }
            bytes.extend_from_slice(&line);
            bytes.extend_from_slice(b"\r\n");
        }
        let head = parse_head(&bytes)?;
        if head.status == 101 {
            return Err(ProxyError::Unsupported("protocol switch".into()));
        }
        if head.status >= 200 {
            return Ok(head);
        }
        // A 100/103 has no body and is followed by a final response. The same
        // absolute deadline and aggregate metadata budget span all interim heads.
    }
}

fn content_length<V: AsRef<[u8]>>(headers: &[(String, V)]) -> Result<Option<u64>, ProxyError> {
    let invalid = || ProxyError::Unsupported("invalid Content-Length".into());
    let mut length = None;
    for (_, field) in headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("content-length"))
    {
        for text in std::str::from_utf8(field.as_ref())
            .map_err(|_| invalid())?
            .split(',')
            .map(|v| v.trim_matches([' ', '\t']))
        {
            if !text.bytes().all(|b| b.is_ascii_digit()) {
                return Err(invalid());
            }
            let n = text.parse::<u64>().map_err(|_| invalid())?;
            if length.is_some_and(|previous| previous != n) {
                return Err(invalid());
            }
            length = Some(n);
        }
    }
    Ok(length)
}

fn status(line: &[u8]) -> Result<u16, ProxyError> {
    let mut parts = line.splitn(3, |&b| b == b' ');
    if !matches!(parts.next(), Some(b"HTTP/1.0" | b"HTTP/1.1")) {
        return Err(ProxyError::BadStatusLine(String::new()));
    }
    let code = parts
        .next()
        .ok_or_else(|| ProxyError::BadStatusLine(String::new()))?;
    axum::http::StatusCode::from_bytes(code)
        .ok()
        .map(|code| code.as_u16())
        .filter(|&n| n < 600)
        .ok_or_else(|| ProxyError::BadStatusCode(String::new()))
}

fn parse_head(bytes: &[u8]) -> Result<ResponseHead, ProxyError> {
    let mut lines = bytes
        .split(|&b| b == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line));
    let status = status(lines.next().unwrap_or_default())?;
    let mut headers = Vec::new();
    let mut chunked = false;
    for line in lines.filter(|line| !line.is_empty()) {
        let invalid = || ProxyError::BadHeader(String::new());
        let colon = line.iter().position(|&b| b == b':').ok_or_else(invalid)?;
        let name = std::str::from_utf8(&line[..colon])
            .ok()
            .filter(|s| is_safe_token(s))
            .ok_or_else(invalid)?
            .to_ascii_lowercase();
        let raw = &line[colon + 1..];
        let start = raw
            .iter()
            .position(|b| !matches!(b, b' ' | b'\t'))
            .unwrap_or(raw.len());
        let end = raw
            .iter()
            .rposition(|b| !matches!(b, b' ' | b'\t'))
            .map_or(start, |p| p + 1);
        let value = HeaderValue::from_bytes(&raw[start..end]).map_err(|_| invalid())?;
        if name == "transfer-encoding" {
            if chunked || !value.as_bytes().eq_ignore_ascii_case(b"chunked") {
                return Err(ProxyError::Unsupported(
                    "unsupported Transfer-Encoding".into(),
                ));
            }
            chunked = true;
        }
        if name == "connection"
            && !value
                .as_bytes()
                .split(|b| *b == b',')
                .map(|s| s.trim_ascii())
                .filter(|s| !s.is_empty())
                .all(|s| std::str::from_utf8(s).is_ok_and(is_safe_token))
        {
            return Err(invalid());
        }
        headers.push((name, value));
    }
    if let Some(len) = content_length(&headers)? {
        if chunked {
            return Err(ProxyError::Unsupported(
                "both Transfer-Encoding and Content-Length".into(),
            ));
        }
        headers.retain(|(k, _)| k != "content-length");
        if status != 204 && status >= 200 {
            headers.push(("content-length".into(), HeaderValue::from(len)));
        }
    }
    Ok(ResponseHead { status, headers })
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
    use futures_util::StreamExt;
    use std::io;

    #[tokio::test]
    async fn metadata_line_budget_counts_bytes_including_crlf() {
        let wire: &[u8] = b"sample\r\nrest";
        let mut reader = BufReader::new(wire);
        assert_eq!(body::line(&mut reader, 8).await.unwrap(), b"sample");
        let mut reader = BufReader::new(wire);
        assert_eq!(
            body::line(&mut reader, 7).await.unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    fn request(target: &str) -> UpstreamRequest {
        UpstreamRequest {
            method: "GET".to_string(),
            target: target.to_string(),
            headers: vec![("X-MT-Auth".to_string(), "app".to_string())],
        }
    }

    /// What the module still reads after its answer was noticed: `None` while its input is
    /// open. `late` bytes are sent before the answer, by an upload that has not seen its end.
    async fn input_after_answer(length: u64, late: &'static [u8]) -> Option<usize> {
        use tokio::io::AsyncReadExt;
        let (gateway, mut module) = UnixStream::pair().unwrap();
        let (read, write) = gateway.into_split();
        let first = futures_util::stream::iter((!late.is_empty()).then_some(late));
        let body = first
            .map(Ok::<_, io::Error>)
            .chain(futures_util::stream::pending());
        let mut upload = upload::send(write, Body::from_stream(body), Some(length), None);
        let mut input = [0; 8];
        if !late.is_empty() {
            assert!(futures_util::FutureExt::now_or_never(&mut upload).is_none());
            assert_eq!(module.read(&mut input).await.unwrap(), late.len());
        }
        let answer = b"HTTP/1.1 409 X\r\ncontent-length: 4\r\n\r\n";
        module.write_all(answer).await.unwrap();
        // Until the runtime has noticed the answer, reading it would still wait.
        read.readable().await.unwrap();
        let mut reader = BufReader::new(read);
        let answer = response_or_upload(&mut reader, upload, Some(length)).await;
        assert!(answer.unwrap().1.is_none());
        let read = tokio::time::timeout(Duration::from_millis(50), module.read(&mut input)).await;
        module.write_all(b"done").await.unwrap();
        let mut rest = [0; 4];
        reader.read_exact(&mut rest).await.unwrap();
        assert_eq!(&rest, b"done");
        read.ok().map(Result::unwrap)
    }

    #[tokio::test]
    async fn only_an_unfinished_upload_ends_the_modules_input() {
        assert_eq!(input_after_answer(0, b"").await, None);
        assert_eq!(input_after_answer(5, b"hello").await, None);
        assert_eq!(input_after_answer(9, b"hello").await, Some(0));
    }

    /// The same order of events with hyper on the other side, as in every module.
    #[tokio::test]
    async fn an_immediate_answer_from_a_real_server_arrives_completely() {
        const PIECES: u64 = 20;
        let socket = std::env::temp_dir().join(format!("mt-answer-{}", std::process::id()));
        let _ = std::fs::remove_file(&socket);
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let slowly = || {
            Body::from_stream(futures_util::stream::unfold(0, |sent| async move {
                tokio::time::sleep(Duration::from_millis(5)).await;
                (sent < PIECES).then(|| (Ok::<_, io::Error>(vec![7; 1000]), sent + 1))
            }))
        };
        let refuse = move || async move { (axum::http::StatusCode::PAYLOAD_TOO_LARGE, slowly()) };
        let routes = axum::routing::get(move || async move { slowly() }).post(refuse);
        let app = axum::Router::new().route("/", routes);
        let server = tokio::spawn(async move { axum::serve(listener, app).await });

        for (method, length, status) in [("GET", 0, 200), ("POST", 1 << 20, 413)] {
            let stream = UnixStream::connect(&socket).await.unwrap();
            let (read, mut write) = stream.into_split();
            let head =
                format!("{method} / HTTP/1.1\r\nhost: x\r\ncontent-length: {length}\r\n\r\n");
            write.write_all(head.as_bytes()).await.unwrap();
            read.readable().await.unwrap();
            let mut reader = BufReader::new(read);
            let body = Body::from(vec![0; length]);
            let length = Some(length as u64);
            let upload = upload::send(write, body, length, None);
            let answer = response_or_upload(&mut reader, upload, length).await;
            let (head, upload) = answer.unwrap();
            assert_eq!(head.status, status);
            let decoder = Decoder::new(reader, Framing::ChunkSize);
            let body = BodyStream::start(decoder, upload, None).into_body();
            let body = axum::body::to_bytes(body, usize::MAX).await;
            let body = body.unwrap_or_else(|error| panic!("{status} was cut off: {error}"));
            assert_eq!(body.len() as u64, PIECES * 1000);
        }
        server.abort();
        let _ = std::fs::remove_file(&socket);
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

    fn chunked(wire: &[u8]) -> Decoder<&[u8]> {
        Decoder::new(BufReader::new(wire), Framing::ChunkSize)
    }

    #[tokio::test]
    async fn decodes_chunked_frames() {
        let mut body = chunked(b"5\r\nhello\r\n0\r\n\r\n");
        assert_eq!(body.next_piece().await.unwrap().unwrap(), "hello");
        assert!(body.next_piece().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_partial_chunk_delivers_available_bytes_before_its_end() {
        let mut body = chunked(b"5\r\nhel");
        assert_eq!(body.next_piece().await.unwrap().unwrap(), "hel");
        assert_eq!(
            body.next_piece().await.unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }

    #[tokio::test]
    async fn accepts_chunk_extensions_and_trailers() {
        let mut body = chunked(b"3;foo=bar\r\nabc\r\n0\r\nX-Checksum: abc\r\n\r\n");
        assert_eq!(body.next_piece().await.unwrap().unwrap(), "abc");
        assert!(body.next_piece().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_bad_chunk_size_is_an_error_not_a_silent_end() {
        assert_eq!(
            chunked(b"zz\r\nabc\r\n")
                .next_piece()
                .await
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }
}
