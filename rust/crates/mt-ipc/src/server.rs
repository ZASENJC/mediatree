//! A minimal HTTP/1.1 server over a `UnixListener`.
//!
//! 03-contracts.md section 3.3 lists the five internal endpoints
//! (`/internal/health`, `/internal/ready`, `/internal/drain`, `/internal/state`,
//! `/internal/metrics`) and 3.2 fixes the transport: HTTP/1.1 over UDS, headers and
//! body passed through as-is.
//!
//! **What this server deliberately does not do**: chunked request bodies, `Expect:
//! 100-continue`, upgrades, pipelining, keep-alive reuse. Internal callers are our own
//! code talking to our own code over a socket nobody else can reach (directory mode
//! `0700`), and every one of those features is a parser surface that request
//! smuggling attacks live in. A request the server does not understand is answered
//! `400` and the connection closed, which is the safe default.
//!
//! The size caps are part of the contract rather than tuning: a module that receives a
//! 100 MB body on an internal endpoint is being attacked, because the gateway's own
//! limit for internal calls is a JSON document of a few kilobytes.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use crate::incoming::{self, AuthLevel, IncomingError};
use crate::socket::{Endpoint, IpcError};

/// Largest request line, including the CRLF.
pub const MAX_REQUEST_LINE: usize = 8 * 1024;
/// Largest single header line.
pub const MAX_HEADER_LINE: usize = 8 * 1024;
/// Largest number of headers.
pub const MAX_HEADERS: usize = 64;
/// Largest request body accepted on an internal endpoint.
pub const MAX_BODY: usize = 1024 * 1024;

/// One parsed request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// HTTP method, verbatim.
    pub method: String,
    /// Request target, verbatim (including the query string).
    pub target: String,
    /// Headers as received, in order, **including** any `X-MT-*` ones - stripping is
    /// the gateway's job, and a module needs to see what actually arrived so it can
    /// refuse a request that still carries them.
    pub headers: Vec<(String, String)>,
    /// Body, up to [`MAX_BODY`].
    pub body: Vec<u8>,
}

impl Request {
    /// The path part of the target, without the query string.
    #[must_use]
    pub fn path(&self) -> &str {
        match self.target.split_once('?') {
            Some((path, _)) => path,
            None => &self.target,
        }
    }

    /// The query string, if any, without the `?`.
    #[must_use]
    pub fn query(&self) -> Option<&str> {
        self.target.split_once('?').map(|(_, query)| query)
    }

    /// Case-insensitive header lookup.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// A response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// Status code.
    pub status: u16,
    /// Reason phrase, sent verbatim.
    pub reason: String,
    /// Headers to add. `Content-Length` and `Connection` are added by the writer.
    pub headers: Vec<(String, String)>,
    /// Body.
    pub body: Vec<u8>,
}

impl Response {
    /// `200` with a JSON body.
    #[must_use]
    pub fn json(body: impl Into<String>) -> Self {
        Self {
            status: 200,
            reason: "OK".to_string(),
            headers: vec![("Content-Type".to_string(), "application/json".to_string())],
            body: body.into().into_bytes(),
        }
    }

    /// `200` with a plain-text body (metrics).
    #[must_use]
    pub fn text(body: impl Into<String>) -> Self {
        Self {
            status: 200,
            reason: "OK".to_string(),
            headers: vec![(
                "Content-Type".to_string(),
                "text/plain; version=0.0.4".to_string(),
            )],
            body: body.into().into_bytes(),
        }
    }

    /// `200` with an empty body (health).
    #[must_use]
    pub fn empty() -> Self {
        Self {
            status: 200,
            reason: "OK".to_string(),
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    /// `503` / `500` style error with a JSON `{"detail": ...}` body, matching the error
    /// envelope every other surface uses (03 section 1.1).
    #[must_use]
    pub fn detail(status: u16, detail: impl AsRef<str>) -> Self {
        let reason = match status {
            400 => "Bad Request",
            401 => "Unauthorized",
            404 => "Not Found",
            405 => "Method Not Allowed",
            429 => "Too Many Requests",
            500 => "Internal Server Error",
            503 => "Service Unavailable",
            _ => "Error",
        };
        // The body is assembled by hand rather than with serde: it is one field, and
        // escaping it with serde_json would require serde_json here.
        let escaped = detail.as_ref().replace('\\', "\\\\").replace('"', "\\\"");
        Self {
            status,
            reason: reason.to_string(),
            headers: vec![("Content-Type".to_string(), "application/json".to_string())],
            body: format!("{{\"detail\":\"{escaped}\"}}").into_bytes(),
        }
    }

    /// `400` for a malformed request.
    fn bad_request(detail: impl AsRef<str>) -> Self {
        Self::detail(400, detail)
    }
}

/// Server configuration.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// Where to listen.
    pub endpoint: Endpoint,
    /// `MT_INTERNAL_TOKEN`, decoded. Empty means "refuse everything" (see
    /// `incoming::authenticate`).
    pub internal_token: Vec<u8>,
    /// Create the parent directory and `chmod 0700` it (03 section 3.1).
    pub create_parent: bool,
}

impl ServerConfig {
    /// Configuration for a module's socket.
    pub fn new(endpoint: Endpoint, internal_token: impl Into<Vec<u8>>) -> Self {
        Self {
            endpoint,
            internal_token: internal_token.into(),
            create_parent: true,
        }
    }
}

/// A bound, listening server.
pub struct Server {
    #[cfg(unix)]
    listener: std::os::unix::net::UnixListener,
    #[cfg(not(unix))]
    _unsupported: (),
    config: ServerConfig,
}

impl Server {
    /// Bind the socket, creating the parent directory with mode `0700`.
    pub fn bind(config: ServerConfig) -> Result<Self, IpcError> {
        #[cfg(unix)]
        {
            if config.create_parent {
                if let Some(parent) = config.endpoint.as_path().parent() {
                    create_private_dir(parent)?;
                }
            }
            // A stale socket file from a previous generation makes `bind` fail with
            // EADDRINUSE. Removing it is safe only because the host owns this
            // directory and a new generation gets a new filename; the generation
            // number is in the path, so an old file means a finished process.
            let _ = std::fs::remove_file(config.endpoint.as_path());
            let listener = std::os::unix::net::UnixListener::bind(config.endpoint.as_path())
                .map_err(IpcError::Io)?;
            Ok(Self { listener, config })
        }
        #[cfg(not(unix))]
        {
            let _ = config;
            Err(IpcError::Unsupported)
        }
    }

    /// The bound endpoint.
    #[must_use]
    pub fn endpoint(&self) -> &Endpoint {
        &self.config.endpoint
    }

    /// Accept and serve exactly one connection, then return.
    ///
    /// Single-shot rather than a loop so the caller keeps control of the accept
    /// policy (drain state, shutdown). C4/C5 wrap this in their own event loop.
    #[cfg(unix)]
    pub fn serve_one(&self, handler: impl Fn(&Request) -> Response) -> Result<(), IpcError> {
        let (stream, _) = self.listener.accept().map_err(IpcError::Io)?;
        self.handle_stream(stream, handler)
    }

    /// Serve `count` connections.
    #[cfg(unix)]
    pub fn serve(
        &self,
        count: usize,
        handler: impl Fn(&Request) -> Response,
    ) -> Result<(), IpcError> {
        for _ in 0..count {
            self.serve_one(&handler)?;
        }
        Ok(())
    }

    /// Handle one already-accepted stream. Public so a caller with its own accept
    /// loop (tokio, or a select over two sockets) can reuse the parsing.
    #[cfg(unix)]
    pub fn handle_stream(
        &self,
        stream: std::os::unix::net::UnixStream,
        handler: impl Fn(&Request) -> Response,
    ) -> Result<(), IpcError> {
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(30)))
            .ok();
        stream
            .set_write_timeout(Some(std::time::Duration::from_secs(30)))
            .ok();

        let mut writer = stream.try_clone().map_err(IpcError::Io)?;
        let mut reader = BufReader::new(stream);
        let response = match read_request(&mut reader) {
            Ok(request) => {
                // Token verification happens here, before the handler, so no handler
                // can forget it. Only the token is checked - a module is not a
                // gateway and legitimately sends no `X-MT-Auth` - and the handler
                // still re-checks the route's level against the gateway's header when
                // the route is a gateway-facing one.
                if let Err(error) =
                    incoming::verify_internal_token(&request.headers, &self.config.internal_token)
                {
                    return write_response(&mut writer, &auth_error_response(error));
                }
                handler(&request)
            }
            Err(error) => error_response(error),
        };
        write_response(&mut writer, &response)
    }
}

/// Map an [`IncomingError`] to the response a module returns.
///
/// `401` for both a missing and a wrong token: distinguishing them would tell an
/// attacker whether their guess had the right length. `403` for a level mismatch,
/// because the caller *was* authenticated - the route just is not for them.
#[must_use]
pub fn auth_error_response(error: IncomingError) -> Response {
    match error {
        IncomingError::MissingInternalToken | IncomingError::BadInternalToken => {
            Response::detail(401, "unauthorized")
        }
        IncomingError::MissingAuth | IncomingError::UnknownAuth(_) => {
            Response::detail(401, "unauthorized")
        }
        IncomingError::InsufficientAuth { .. } => Response::detail(403, "forbidden"),
    }
}

fn error_response(error: IpcError) -> Response {
    match &error {
        IpcError::Malformed(reason) => Response::bad_request(reason),
        IpcError::TooLarge { .. } => Response::detail(413, error.to_string()),
        // A read error before a full request arrived is not something the caller can
        // fix; 400 keeps it out of the 5xx budget while closing the connection.
        IpcError::Io(_) => Response::bad_request("incomplete request"),
        other => Response::detail(500, other.to_string()),
    }
}

/// Create `path` (and parents) with mode `0700`.
///
/// 03 section 3.1 requires the run directory to be `0700` and owned by the running
/// user. Not doing so would let any process in the container connect to a module
/// socket and skip the gateway entirely.
#[cfg(unix)]
fn create_private_dir(path: &Path) -> Result<(), IpcError> {
    use std::os::unix::fs::DirBuilderExt;
    if path.exists() {
        return Ok(());
    }
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(IpcError::Io)
}

/// Read and parse one HTTP/1.1 request from any buffered reader.
///
/// Generic over the reader so the parser can be unit-tested from a `Cursor` without a
/// socket; the socket path passes a `BufReader<UnixStream>`.
pub fn read_request<R: BufRead>(reader: &mut R) -> Result<Request, IpcError> {
    let mut request_line = String::new();
    read_line_limited(reader, &mut request_line, MAX_REQUEST_LINE, "request line")?;
    let request_line = request_line.trim_end_matches(['\r', '\n']).to_string();
    let mut parts = request_line.split(' ');
    let method = parts
        .next()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| IpcError::Malformed("empty request line".to_string()))?
        .to_string();
    let target = parts
        .next()
        .ok_or_else(|| IpcError::Malformed("missing request target".to_string()))?
        .to_string();
    // The version is required to be HTTP/1.x; anything else (HTTP/0.9, HTTP/2
    // preface) is not what our gateway sends.
    let version = parts
        .next()
        .ok_or_else(|| IpcError::Malformed("missing HTTP version".to_string()))?;
    if !version.starts_with("HTTP/1.") {
        return Err(IpcError::Malformed(format!(
            "unsupported version {version:?}"
        )));
    }
    if parts.next().is_some() {
        return Err(IpcError::Malformed(
            "extra tokens after the HTTP version".to_string(),
        ));
    }

    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        read_line_limited(reader, &mut line, MAX_HEADER_LINE, "header line")?;
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        if headers.len() >= MAX_HEADERS {
            return Err(IpcError::TooLarge {
                what: "header count",
                limit: MAX_HEADERS,
            });
        }
        // Obsolete line folding (a continuation line starting with whitespace) is
        // refused: it is the mechanism behind request smuggling, and no internal
        // caller sends it. Checked before the colon split so the error names the real
        // problem instead of "header without a colon".
        if line.starts_with(' ') || line.starts_with('\t') {
            return Err(IpcError::Malformed("folded header line".to_string()));
        }
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| IpcError::Malformed("header without a colon".to_string()))?;
        if name.is_empty() {
            return Err(IpcError::Malformed("empty header name".to_string()));
        }
        headers.push((name.to_string(), value.trim_start().to_string()));
    }

    let body = read_body(reader, &headers)?;
    Ok(Request {
        method,
        target,
        headers,
        body,
    })
}

/// Read one CRLF-terminated line, refusing anything over `limit` bytes.
fn read_line_limited<R: BufRead>(
    reader: &mut R,
    buffer: &mut String,
    limit: usize,
    what: &'static str,
) -> Result<(), IpcError> {
    // `read_line` has no bound, so the length is checked after each byte via
    // `take`-style manual reading. A 10-byte limit loop is slower than `read_line`
    // but this is an internal socket with tiny messages.
    let mut bytes = Vec::new();
    loop {
        let mut byte = [0u8; 1];
        match reader.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) => return Err(IpcError::Io(error)),
        }
        if bytes.len() >= limit {
            return Err(IpcError::TooLarge { what, limit });
        }
        bytes.push(byte[0]);
        if byte[0] == b'\n' {
            break;
        }
    }
    if bytes.is_empty() {
        return Err(IpcError::Malformed(format!("empty {what}")));
    }
    match String::from_utf8(bytes) {
        Ok(text) => {
            buffer.push_str(&text);
            Ok(())
        }
        Err(_) => Err(IpcError::Malformed(format!("{what} is not UTF-8"))),
    }
}

/// Read the body according to `Content-Length`.
///
/// `Transfer-Encoding` is refused outright. Accepting chunked bodies would mean
/// implementing a second body framing, and the smuggling class of bugs lives exactly
/// where a server honours both headers; the gateway sends `Content-Length`.
fn read_body<R: BufRead>(
    reader: &mut R,
    headers: &[(String, String)],
) -> Result<Vec<u8>, IpcError> {
    if headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("transfer-encoding"))
    {
        return Err(IpcError::Malformed(
            "chunked request bodies are not supported on internal endpoints".to_string(),
        ));
    }

    let lengths: Vec<&str> = headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .map(|(_, value)| value.as_str())
        .collect();
    // Duplicate `Content-Length` is the canonical smuggling vector; refuse rather
    // than pick one.
    if lengths.len() > 1 {
        return Err(IpcError::Malformed("duplicate Content-Length".to_string()));
    }
    let Some(raw) = lengths.first() else {
        return Ok(Vec::new());
    };
    let length: usize = raw
        .parse()
        .map_err(|_| IpcError::Malformed(format!("bad Content-Length {raw:?}")))?;
    if length > MAX_BODY {
        return Err(IpcError::TooLarge {
            what: "request body",
            limit: MAX_BODY,
        });
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body).map_err(IpcError::Io)?;
    Ok(body)
}

/// Write a response, then close.
pub fn write_response<W: Write>(stream: &mut W, response: &Response) -> Result<(), IpcError> {
    let mut head = format!("HTTP/1.1 {} {}\r\n", response.status, response.reason);
    for (name, value) in &response.headers {
        // A header value containing CR/LF would inject a second header. The values
        // here are ours, but the check costs nothing and a future handler returning a
        // user-controlled string cannot break the framing.
        if value.contains(['\r', '\n']) || name.contains(['\r', '\n', ':']) {
            return Err(IpcError::Malformed(
                "header value contains a control character".to_string(),
            ));
        }
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!("Content-Length: {}\r\n", response.body.len()));
    head.push_str("Connection: close\r\n\r\n");
    stream.write_all(head.as_bytes()).map_err(IpcError::Io)?;
    stream.write_all(&response.body).map_err(IpcError::Io)?;
    stream.flush().map_err(IpcError::Io)
}

/// `0700`-mode directory path for a module's socket. Exposed for the host's
/// directory bootstrap.
pub fn run_directory(module_id: &str) -> PathBuf {
    Path::new(crate::socket::RUN_ROOT).join(module_id)
}

/// Is a route's declared level satisfied by what the gateway granted?
///
/// Thin wrapper so a handler can write `require!(...)`-style code without importing
/// [`AuthLevel`] directly.
pub fn check_level(granted: AuthLevel, required: AuthLevel) -> Result<(), IncomingError> {
    if granted.satisfies(required) {
        Ok(())
    } else {
        Err(IncomingError::InsufficientAuth { required, granted })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_detail_escapes_quotes_and_backslashes() {
        let response = Response::detail(500, "say \"hi\" \\ now");
        assert_eq!(
            String::from_utf8(response.body).unwrap(),
            r#"{"detail":"say \"hi\" \\ now"}"#
        );
    }

    #[test]
    fn auth_errors_map_to_401_and_403() {
        assert_eq!(
            auth_error_response(IncomingError::MissingInternalToken).status,
            401
        );
        assert_eq!(
            auth_error_response(IncomingError::BadInternalToken).status,
            401
        );
        assert_eq!(
            auth_error_response(IncomingError::InsufficientAuth {
                required: AuthLevel::App,
                granted: AuthLevel::Public,
            })
            .status,
            403
        );
    }

    #[test]
    fn request_target_splits_path_and_query() {
        let request = Request {
            method: "GET".to_string(),
            target: "/internal/state?gen=3".to_string(),
            headers: Vec::new(),
            body: Vec::new(),
        };
        assert_eq!(request.path(), "/internal/state");
        assert_eq!(request.query(), Some("gen=3"));

        let bare = Request {
            method: "GET".to_string(),
            target: "/internal/health".to_string(),
            headers: Vec::new(),
            body: Vec::new(),
        };
        assert_eq!(bare.path(), "/internal/health");
        assert_eq!(bare.query(), None);
    }

    #[test]
    fn level_checking_matches_the_lattice() {
        assert!(check_level(AuthLevel::App, AuthLevel::Media).is_ok());
        assert!(check_level(AuthLevel::Media, AuthLevel::App).is_err());
        assert!(check_level(AuthLevel::Public, AuthLevel::Public).is_ok());
    }
}
