//! A tiny HTTP/1.1 client over **both** transports the demo needs: TCP (what a
//! browser and `curl` use to reach the gateway) and Unix domain sockets (what the
//! host and gateway use to reach a module).
//!
//! # Why hand-written
//!
//! Two reasons, both about honesty of the measurement:
//!
//! 1. **Latency samples must include connection setup**, because a 503 that arrives
//!    after the gateway failed to `connect()` is exactly the latency `08 §4.1`
//!    bounds at one second. A pooled client would hide that.
//! 2. **The UDS side has to send raw headers** (`X-MT-Internal-Token`,
//!    `X-MT-Auth`) and observe the raw status line. A high-level client would
//!    normalise away the differences the assertions are about.
//!
//! The parser is deliberately strict about framing (`Content-Length` or chunked,
//! `Connection: close`) and deliberately simple about everything else: no keep-alive
//! pool, no redirects, no TLS.

use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UnixStream};

/// Where to send the request.
#[derive(Debug, Clone)]
pub enum Target {
    /// `http://host:port` — the gateway as a browser sees it.
    Tcp {
        /// Host name or IP.
        host: String,
        /// Port.
        port: u16,
    },
    /// A Unix domain socket — a module as the gateway sees it.
    Unix(std::path::PathBuf),
}

impl Target {
    /// A loopback TCP target.
    #[must_use]
    pub fn tcp(port: u16) -> Self {
        Self::Tcp {
            host: "127.0.0.1".to_string(),
            port,
        }
    }

    /// A Unix socket target.
    #[must_use]
    pub fn unix(path: impl Into<std::path::PathBuf>) -> Self {
        Self::Unix(path.into())
    }

}

/// One request.
#[derive(Debug, Clone)]
pub struct Request {
    /// HTTP method, upper-case.
    pub method: String,
    /// Origin-form target, including the query string.
    pub target: String,
    /// Headers, sent in order.
    pub headers: Vec<(String, String)>,
    /// Body bytes.
    pub body: Vec<u8>,
    /// Overall deadline.
    pub timeout: Duration,
}

impl Request {
    /// A `GET` with no extra headers.
    #[must_use]
    pub fn get(target: impl Into<String>) -> Self {
        Self {
            method: "GET".to_string(),
            target: target.into(),
            headers: Vec::new(),
            body: Vec::new(),
            timeout: Duration::from_secs(30),
        }
    }

    /// A `POST` with a JSON body.
    #[must_use]
    pub fn post_json(target: impl Into<String>, body: impl Into<String>) -> Self {
        let body = body.into();
        Self {
            method: "POST".to_string(),
            target: target.into(),
            headers: vec![(
                "Content-Type".to_string(),
                "application/json".to_string(),
            )],
            body: body.into_bytes(),
            timeout: Duration::from_secs(30),
        }
    }

    /// Adds a header.
    #[must_use]
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// Adds HTTP Basic credentials.
    #[must_use]
    pub fn basic(self, user: &str, password: &str) -> Self {
        self.header("Authorization", basic(user, password))
    }

    /// Adds a bearer token.
    #[must_use]
    pub fn bearer(self, token: &str) -> Self {
        self.header("Authorization", format!("Bearer {token}"))
    }

    /// Overrides the deadline.
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// `Basic base64(user:password)`.
    #[must_use]
    pub fn basic_value(user: &str, password: &str) -> String {
        basic(user, password)
    }
}

fn basic(user: &str, password: &str) -> String {
    use base64::Engine as _;
    let raw = format!("{user}:{password}");
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(raw.as_bytes())
    )
}

/// One response.
#[derive(Debug, Clone)]
pub struct Response {
    /// Status code.
    pub status: u16,
    /// Headers, lower-cased names, original order.
    pub headers: Vec<(String, String)>,
    /// Body bytes.
    pub body: Vec<u8>,
    /// Wall-clock round trip, including connect.
    pub elapsed: Duration,
}

impl Response {
    /// The body as UTF-8 (lossy).
    #[must_use]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
    }

    /// The body parsed as JSON, or `None`.
    #[must_use]
    pub fn json(&self) -> Option<serde_json::Value> {
        serde_json::from_slice(&self.body).ok()
    }

    /// The first value of header `name` (case-insensitive).
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        let needle = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(&needle))
            .map(|(_, value)| value.as_str())
    }

    /// The body length in bytes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.body.len()
    }

    /// A one-line summary for an evidence block.
    #[must_use]
    pub fn summary(&self) -> String {
        format!(
            "HTTP {} · {} bytes · {:.3} ms{}",
            self.status,
            self.body.len(),
            self.elapsed.as_secs_f64() * 1000.0,
            if self.body.is_empty() {
                String::new()
            } else {
                format!(" · {}", truncate(&self.text(), 400))
            }
        )
    }
}

fn truncate(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let mut cut = limit;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}…", &text[..cut])
}

/// Why a request did not produce a response.
#[derive(Debug)]
pub enum HttpError {
    /// `connect()` failed: nothing is listening.
    Connect(String),
    /// The peer accepted and then misbehaved.
    Protocol(String),
    /// An I/O error.
    Io(String),
    /// The deadline elapsed.
    Timeout,
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Connect(detail) => write!(formatter, "connect failed: {detail}"),
            Self::Protocol(detail) => write!(formatter, "protocol error: {detail}"),
            Self::Io(detail) => write!(formatter, "io error: {detail}"),
            Self::Timeout => write!(formatter, "timed out"),
        }
    }
}

impl std::error::Error for HttpError {}

/// Sends `request` to `target`.
///
/// # Errors
///
/// [`HttpError`] when the connection cannot be made, the deadline elapses, or the
/// peer's bytes do not parse.
pub async fn send(target: &Target, request: &Request) -> Result<Response, HttpError> {
    let started = Instant::now();
    let work = async {
        match target {
            Target::Tcp { host, port } => {
                let stream = TcpStream::connect((host.as_str(), *port))
                    .await
                    .map_err(|error| HttpError::Connect(format!("{host}:{port}: {error}")))?;
                exchange(stream, request).await
            }
            Target::Unix(path) => {
                let stream = UnixStream::connect(path).await.map_err(|error| {
                    HttpError::Connect(format!("{}: {error}", path.display()))
                })?;
                exchange(stream, request).await
            }
        }
    };
    match tokio::time::timeout(request.timeout, work).await {
        Ok(Ok(mut response)) => {
            response.elapsed = started.elapsed();
            Ok(response)
        }
        Ok(Err(error)) => Err(error),
        Err(_) => Err(HttpError::Timeout),
    }
}

async fn exchange<S>(mut stream: S, request: &Request) -> Result<Response, HttpError>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let mut head = format!("{} {} HTTP/1.1\r\n", request.method, request.target);
    let mut has_host = false;
    for (name, value) in &request.headers {
        if name.eq_ignore_ascii_case("host") {
            has_host = true;
        }
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if !has_host {
        head.push_str("Host: mediatree\r\n");
    }
    head.push_str(&format!("Content-Length: {}\r\n", request.body.len()));
    // One request per connection: it is what makes "connect refused" observable as
    // a connect error rather than a pool miss, and it is what `Connection: close`
    // tells the peer to do anyway (`C5` sets it on every upstream request).
    head.push_str("Connection: close\r\n\r\n");
    stream
        .write_all(head.as_bytes())
        .await
        .map_err(|error| HttpError::Io(error.to_string()))?;
    if !request.body.is_empty() {
        stream
            .write_all(&request.body)
            .await
            .map_err(|error| HttpError::Io(error.to_string()))?;
    }
    stream
        .flush()
        .await
        .map_err(|error| HttpError::Io(error.to_string()))?;

    // Read **exactly** the framed response, then stop.
    //
    // Reading until EOF instead would make every measurement depend on the server's
    // keep-alive behaviour rather than on the response: axum keeps a
    // `Connection: close` connection open until hyper's own idle timeout, which
    // measured as ~5 s per request and turned a 1 ms list route into a 5,000 ms p50.
    // The first version of this client did that, and the p99 "increase" it reported
    // was really the client's own wait.
    let mut buffer = Vec::with_capacity(8192);
    let mut chunk = [0u8; 16384];
    let mut framing: Option<Framing> = None;
    loop {
        if let Some(framing) = framing {
            if let Some(header_end) = find_subslice(&buffer, b"\r\n\r\n") {
                let body = &buffer[header_end + 4..];
                if framing.is_complete(body) {
                    break;
                }
            }
        }
        let read = stream
            .read(&mut chunk)
            .await
            .map_err(|error| HttpError::Io(error.to_string()))?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if framing.is_none() {
            framing = Framing::from_head(&buffer);
        }
    }
    parse(&buffer)
}

/// Parses a complete HTTP/1.1 response held in `buffer`.
///
/// Exposed for the unit tests and for the stream recorder, which parses what it
/// already drained.
///
/// # Errors
///
/// [`HttpError::Protocol`] for a malformed status line, headers, or framing.
pub fn parse(buffer: &[u8]) -> Result<Response, HttpError> {
    let header_end = find_subslice(buffer, b"\r\n\r\n")
        .ok_or_else(|| HttpError::Protocol("no header terminator".to_string()))?;
    let head = String::from_utf8_lossy(&buffer[..header_end]).to_string();
    let mut lines = head.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| HttpError::Protocol("empty response".to_string()))?;
    let mut parts = status_line.splitn(3, ' ');
    let _version = parts.next();
    let status = parts
        .next()
        .ok_or_else(|| HttpError::Protocol(format!("bad status line {status_line:?}")))?
        .parse::<u16>()
        .map_err(|error| HttpError::Protocol(format!("bad status {status_line:?}: {error}")))?;
    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(HttpError::Protocol(format!("bad header {line:?}")));
        };
        headers.push((
            name.trim().to_ascii_lowercase(),
            value.trim().to_string(),
        ));
    }
    let body_start = header_end + 4;
    let rest = &buffer[body_start..];
    let transfer_encoding = headers
        .iter()
        .find(|(name, _)| name == "transfer-encoding")
        .map(|(_, value)| value.to_ascii_lowercase());
    let content_length = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.parse::<usize>().ok());

    let body = match transfer_encoding.as_deref() {
        Some(value) if value.contains("chunked") => decode_chunked(rest)?,
        _ => match content_length {
            Some(length) => {
                if rest.len() < length {
                    return Err(HttpError::Protocol(format!(
                        "content-length {length} but only {} bytes arrived",
                        rest.len()
                    )));
                }
                rest[..length].to_vec()
            }
            None => rest.to_vec(),
        },
    };

    Ok(Response {
        status,
        headers,
        body,
        elapsed: Duration::ZERO,
    })
}

/// How the response body is framed, so the reader knows when to stop.
#[derive(Debug, Clone, Copy)]
enum Framing {
    /// `Content-Length: n`.
    Length(usize),
    /// `Transfer-Encoding: chunked`: complete at the zero chunk.
    Chunked,
    /// Neither header: the body ends at EOF, which is the only case that still has
    /// to wait for the peer to close.
    UntilEof,
}

impl Framing {
    fn from_head(buffer: &[u8]) -> Option<Self> {
        let header_end = find_subslice(buffer, b"\r\n\r\n")?;
        let head = String::from_utf8_lossy(&buffer[..header_end]).to_ascii_lowercase();
        if head.contains("transfer-encoding: chunked") {
            return Some(Self::Chunked);
        }
        for line in head.split("\r\n") {
            if let Some(value) = line.strip_prefix("content-length:") {
                if let Ok(length) = value.trim().parse::<usize>() {
                    return Some(Self::Length(length));
                }
            }
        }
        Some(Self::UntilEof)
    }

    fn is_complete(self, body: &[u8]) -> bool {
        match self {
            Self::Length(length) => body.len() >= length,
            Self::Chunked => chunked_complete(body),
            Self::UntilEof => false,
        }
    }
}

/// Whether `body` ends with the chunked terminator (`0\r\n\r\n`).
fn chunked_complete(body: &[u8]) -> bool {
    // Walk the chunks rather than searching for the terminator: a chunk's payload may
    // itself contain `0\r\n\r\n`, which a substring search would call the end.
    let mut rest = body;
    loop {
        let Some(end) = find_subslice(rest, b"\r\n") else {
            return false;
        };
        let Ok(size) = usize::from_str_radix(
            String::from_utf8_lossy(&rest[..end])
                .split(';')
                .next()
                .unwrap_or("")
                .trim(),
            16,
        ) else {
            return false;
        };
        rest = &rest[end + 2..];
        if size == 0 {
            return true;
        }
        if rest.len() < size + 2 {
            return false;
        }
        rest = &rest[size + 2..];
    }
}

fn decode_chunked(mut rest: &[u8]) -> Result<Vec<u8>, HttpError> {
    let mut out = Vec::new();
    loop {
        let Some(end) = find_subslice(rest, b"\r\n") else {
            return Err(HttpError::Protocol("chunked: no size line".to_string()));
        };
        let size_line = String::from_utf8_lossy(&rest[..end]).to_string();
        let size_text = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|error| HttpError::Protocol(format!("chunked size {size_text:?}: {error}")))?;
        rest = &rest[end + 2..];
        if size == 0 {
            return Ok(out);
        }
        if rest.len() < size + 2 {
            return Err(HttpError::Protocol("chunked: short chunk".to_string()));
        }
        out.extend_from_slice(&rest[..size]);
        rest = &rest[size + 2..];
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_fixed_length_response() {
        // The status line, headers and body the gateway's 503 carries
        // (`local::module_unavailable`), with `Content-Length` computed rather than
        // hand-counted: the first version of this test hard-coded 62 for a 31-byte body
        // and was the only failing test in the crate.
        let body = "{\"detail\":\"模块暂不可用\"}";
        let raw = format!(
            "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let response = parse(raw.as_bytes()).expect("parses");
        assert_eq!(response.status, 503);
        assert_eq!(response.header("content-type"), Some("application/json"));
        assert_eq!(response.len(), body.len());
        assert_eq!(response.text(), body);
    }

    #[test]
    fn parses_a_chunked_response() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        let response = parse(raw).expect("parses");
        assert_eq!(response.text(), "hello world");
    }

    #[test]
    fn a_short_body_is_a_protocol_error_not_a_truncated_success() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nshort";
        assert!(parse(raw).is_err());
    }

    #[test]
    fn basic_credentials_are_the_expected_header() {
        assert_eq!(
            Request::basic_value("admin", "secret"),
            "Basic YWRtaW46c2VjcmV0"
        );
    }
}
