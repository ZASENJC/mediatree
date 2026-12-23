//! The internal caller side: a blocking HTTP/1.1 client over a Unix socket.
//!
//! Used by a module to call host (`MT_HOST_SOCKET`) or storaged
//! (`MT_STORAGED_SOCKET`), per 03-contracts.md section 3.1. Every call carries
//! `X-MT-Internal-Token` and `X-MT-Request-Id`, because host authenticates its callers
//! exactly the way a module authenticates the gateway.
//!
//! The client sends `Connection: close` and reads until EOF rather than implementing
//! keep-alive: an internal call is one request, and a persistent connection would have
//! to detect a half-closed peer to avoid hanging on the next call. The cost is one
//! `connect()` per internal call, which on a UDS is a memcpy.

use std::future::Future;
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::time::Instant;

use crate::deadline;
use crate::server::{MAX_BODY, MAX_HEADERS, MAX_HEADER_LINE, MAX_REQUEST_LINE};
use crate::socket::{connect_async, Endpoint, IpcError};

/// Default deadline for one internal call.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// A configured internal client.
#[derive(Debug, Clone)]
pub struct InternalClient {
    endpoint: Endpoint,
    token: String,
    request_id: String,
    timeout: Duration,
    /// Size cap for the response body.
    max_body: usize,
}

impl InternalClient {
    /// Build a client for one endpoint.
    #[must_use]
    pub fn new(endpoint: Endpoint, token: impl Into<String>) -> Self {
        Self {
            endpoint,
            token: token.into(),
            request_id: String::new(),
            timeout: DEFAULT_TIMEOUT,
            max_body: MAX_BODY,
        }
    }

    /// Build a client from a `sockaddr` path string.
    pub fn from_path(
        path: impl AsRef<std::path::Path>,
        token: impl Into<String>,
    ) -> Result<Self, IpcError> {
        Ok(Self::new(Endpoint::new(path)?, token))
    }

    /// Set the `X-MT-Request-Id` sent with every call. Empty means the header is
    /// omitted, which host treats as "no correlation" rather than as an error.
    #[must_use]
    pub fn with_request_id(mut self, request_id: impl Into<String>) -> Self {
        self.request_id = request_id.into();
        self
    }

    /// Set the deadline.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Set the response body cap.
    #[must_use]
    pub fn with_max_body(mut self, max_body: usize) -> Self {
        self.max_body = max_body;
        self
    }

    /// The endpoint this client talks to.
    #[must_use]
    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// `GET path`.
    pub fn get(&self, path: &str) -> Result<CallResponse, IpcError> {
        self.send("GET", path, None)
    }

    /// `POST path` with a JSON body.
    pub fn post(&self, path: &str, body: &str) -> Result<CallResponse, IpcError> {
        self.send("POST", path, Some(body.as_bytes()))
    }

    /// Perform a request.
    pub fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
    ) -> Result<CallResponse, IpcError> {
        let end = deadline::after(std::time::Instant::now().into(), self.timeout)?;
        deadline::blocking(self.send_until(end, method, path, body, connect_async(&self.endpoint)))
    }

    /// Perform one call on the current Tokio runtime. Dropping the future closes
    /// the connection and cancels pending I/O. A request already sent can still
    /// be processed by its peer.
    pub async fn send_async(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
    ) -> Result<CallResponse, IpcError> {
        let end = deadline::after(Instant::now(), self.timeout)?;
        self.send_until(end, method, path, body, connect_async(&self.endpoint))
            .await
    }

    async fn send_until<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        end: Instant,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        connect: impl Future<Output = Result<S, IpcError>>,
    ) -> Result<CallResponse, IpcError> {
        deadline::until(end, async {
            let body = body.unwrap_or_default();
            let head = self.request_head(method, path, body.len())?;
            let mut stream = connect.await?;
            // The timer wheel may wake later than the precise Instant. Check it
            // again before handing the first request byte to the transport.
            deadline::check(end)?;
            stream.write_all(head.as_bytes()).await?;
            stream.write_all(body).await?;
            stream.flush().await?;
            read_response(stream, self.max_body).await
        })
        .await
    }

    fn request_head(&self, method: &str, path: &str, body_len: usize) -> Result<String, IpcError> {
        if method.len().saturating_add(path.len()) > MAX_REQUEST_LINE - b"  HTTP/1.1\r\n".len() {
            return Err(IpcError::TooLarge {
                what: "request line",
                limit: MAX_REQUEST_LINE,
            });
        }
        if self.token.len() > MAX_HEADER_LINE - b"X-MT-Internal-Token: \r\n".len()
            || self.request_id.len() > MAX_HEADER_LINE - b"X-MT-Request-Id: \r\n".len()
        {
            return Err(IpcError::TooLarge {
                what: "request header",
                limit: MAX_HEADER_LINE,
            });
        }
        // The target must be a path, not an absolute URL: an absolute URL here would
        // mean the caller is confused about which socket it is talking to, and a
        // value like `http://evil/` would be sent verbatim as the request line.
        if !path.starts_with('/') || path.contains("://") {
            return Err(IpcError::Malformed(format!(
                "internal call target must be a path starting with '/', got {path:?}"
            )));
        }
        if path.contains(['\r', '\n', ' ']) {
            return Err(IpcError::Malformed(
                "internal call target contains a control character or space".to_string(),
            ));
        }

        let mut head = format!("{method} {path} HTTP/1.1\r\n");
        head.push_str("Host: mediatree\r\n");
        head.push_str(&format!("X-MT-Internal-Token: {}\r\n", self.token));
        if !self.request_id.is_empty() {
            head.push_str(&format!("X-MT-Request-Id: {}\r\n", self.request_id));
        }
        if body_len > 0 {
            head.push_str("Content-Type: application/json\r\n");
        }
        head.push_str(&format!("Content-Length: {body_len}\r\n"));
        head.push_str("Connection: close\r\n\r\n");
        Ok(head)
    }
}

/// A response from an internal call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallResponse {
    /// Status code.
    pub status: u16,
    /// Headers, lowercased names for predictable lookup.
    pub headers: Vec<(String, String)>,
    /// Body.
    pub body: Vec<u8>,
}

impl CallResponse {
    /// Was the status 2xx?
    #[must_use]
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// Body as UTF-8, lossily.
    #[must_use]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
    }

    /// Header lookup, case-insensitive.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

async fn read_response(
    stream: impl AsyncRead + Unpin,
    max_body: usize,
) -> Result<CallResponse, IpcError> {
    let mut reader = BufReader::new(stream);
    let status_line = read_line(&mut reader).await?;
    let status_line = status_line.trim_end_matches(['\r', '\n']);
    let mut parts = status_line.split(' ');
    let version = parts
        .next()
        .ok_or_else(|| IpcError::Malformed("empty status line".to_string()))?;
    if !version.starts_with("HTTP/1.") {
        return Err(IpcError::Malformed(format!(
            "unsupported response version {version:?}"
        )));
    }
    let status: u16 = parts
        .next()
        .ok_or_else(|| IpcError::Malformed("missing status code".to_string()))?
        .parse()
        .map_err(|_| IpcError::Malformed("bad status code".to_string()))?;

    let mut headers = Vec::new();
    loop {
        let line = read_line(&mut reader).await?;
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
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| IpcError::Malformed("header without a colon".to_string()))?;
        headers.push((name.to_string(), value.trim_start().to_string()));
    }

    // `Content-Length` when present, otherwise read to EOF. The server always sends
    // it; the fallback keeps a third-party implementation working.
    let declared: Option<usize> = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.parse().ok());
    let mut body = Vec::new();
    match declared {
        Some(length) => {
            if length > max_body {
                return Err(IpcError::TooLarge {
                    what: "response body",
                    limit: max_body,
                });
            }
            body.resize(length, 0);
            reader.read_exact(&mut body).await?;
        }
        None => {
            let mut limited = reader.take((max_body as u64).saturating_add(1));
            limited.read_to_end(&mut body).await?;
            if body.len() > max_body {
                return Err(IpcError::TooLarge {
                    what: "response body",
                    limit: max_body,
                });
            }
        }
    }

    Ok(CallResponse {
        status,
        headers,
        body,
    })
}

async fn read_line(reader: &mut (impl AsyncBufReadExt + Unpin)) -> Result<String, IpcError> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_HEADER_LINE as u64 + 1)
        .read_until(b'\n', &mut bytes)
        .await?;
    if bytes.len() > MAX_HEADER_LINE {
        return Err(IpcError::TooLarge {
            what: "response line",
            limit: MAX_HEADER_LINE,
        });
    }
    String::from_utf8(bytes)
        .map_err(|_| IpcError::Malformed("response line is not UTF-8".to_string()))
}

/// Filesystem path of a socket from the environment, for services that read
/// `MT_HOST_SOCKET` / `MT_STORAGED_SOCKET`.
#[must_use]
pub fn endpoint_from_env(variable: &str) -> Option<PathBuf> {
    std::env::var(variable)
        .ok()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

#[cfg(test)]
mod deadline_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_target_that_is_not_a_path_is_refused() {
        // `Endpoint::new` needs an absolute path, so a client is built against a
        // temporary socket that never gets connected to: the target check runs first.
        let client = InternalClient::from_path("/tmp/mt-ipc-never.sock", "token").unwrap();
        for bad in ["internal/health", "http://evil/x", "/x\r\nX-MT-Auth: app"] {
            let error = client.get(bad).unwrap_err();
            assert!(
                matches!(error, IpcError::Malformed(_)),
                "{bad:?} gave {error:?}"
            );
        }
    }

    #[test]
    fn endpoint_from_env_ignores_an_empty_value() {
        std::env::set_var("MT_TEST_SOCKET", "");
        assert!(endpoint_from_env("MT_TEST_SOCKET").is_none());
        std::env::set_var("MT_TEST_SOCKET", "/run/mediatree/host/1.sock");
        assert_eq!(
            endpoint_from_env("MT_TEST_SOCKET"),
            Some(PathBuf::from("/run/mediatree/host/1.sock"))
        );
        std::env::remove_var("MT_TEST_SOCKET");
    }
}
