//! The module-side client for the host's `/internal/*` API (03-contracts.md §3.4).
//!
//! Only one endpoint is needed by this card — `GET /internal/config` plus a
//! subscription to `config.changed` — but the client is written as a general HTTP/1.1
//! over UDS caller so C4/C6 can add `capabilities/resolve`, `tasks*` and
//! `events/publish` without another transport.
//!
//! # Transport
//!
//! `hyper`'s HTTP/1.1 client over a `tokio::net::UnixStream`, one connection per
//! request. No connection pool: a module makes a handful of internal calls per
//! minute (config at start-up, a snapshot per `config.changed`), and a pool would
//! add a mutable structure whose lifetime nobody owns. If a later card needs
//! throughput, the pool belongs in `mt-ipc` (C7), not here.
//!
//! # Security notes a reviewer should check
//!
//! * **No URL comes from request data.** [`InternalClient`] is built from
//!   `MT_HOST_SOCKET` and the paths are literals, so there is no SSRF surface.
//! * **The token is always attached.** 03 §3.4: "调用时都要带 `X-MT-Internal-Token`".
//!   [`InternalClient::get`] cannot be made to omit it.
//! * **Bodies are bounded.** [`MAX_BODY_BYTES`] caps what a single response may
//!   hand back, so a broken host cannot make a module allocate without limit
//!   (06 §6 item 5: no unbounded structures).
//! * **The token never appears in an error message.** [`ClientError`] carries the
//!   path and the status, never the headers.

use std::path::{Path, PathBuf};
use std::time::Duration;

use http_body_util::BodyExt as _;
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use serde::de::DeserializeOwned;

use crate::headers::INTERNAL_TOKEN_HEADER;
use crate::token::InternalToken;

/// Largest body this client accepts from the host.
///
/// The config document is the biggest thing a module asks for, and `data/config.json`
/// is a few hundred bytes; 1 MiB leaves room for `/internal/capabilities/resolve`
/// and a task list without being a memory risk.
pub const MAX_BODY_BYTES: usize = 1024 * 1024;

/// Default per-call timeout.
///
/// A module's start-up must not hang because the host is wedged; 04 §1's
/// `health.ready_timeout_ms` (10 s default) is the overall budget, so one internal
/// call gets 5 s.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

/// Why an internal call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientError {
    /// The socket could not be connected.
    Connect {
        /// Path that was dialled.
        socket: String,
        /// The OS error, rendered.
        reason: String,
    },
    /// The host answered a non-2xx status.
    Status {
        /// Path that was called.
        path: String,
        /// The status code.
        status: u16,
        /// Up to 256 bytes of the body, for the operator's log line.
        body: String,
    },
    /// The response body exceeded [`MAX_BODY_BYTES`].
    TooLarge {
        /// Path that was called.
        path: String,
    },
    /// The response body was not the JSON shape the caller expected.
    Decode {
        /// Path that was called.
        path: String,
        /// The serde error, rendered.
        reason: String,
    },
    /// The transport failed after the connection was established.
    Transport {
        /// Path that was called.
        path: String,
        /// The hyper error, rendered.
        reason: String,
    },
    /// The call did not finish within its timeout.
    Timeout {
        /// Path that was called.
        path: String,
    },
    /// No `MT_HOST_SOCKET` was configured, so there is nobody to call.
    NoHostSocket,
}

impl ClientError {
    /// The machine-readable code, for the caller's log line.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            ClientError::Connect { .. } => "connect",
            ClientError::Status { .. } => "status",
            ClientError::TooLarge { .. } => "too_large",
            ClientError::Decode { .. } => "decode",
            ClientError::Transport { .. } => "transport",
            ClientError::Timeout { .. } => "timeout",
            ClientError::NoHostSocket => "no_host_socket",
        }
    }
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::Connect { socket, reason } => write!(
                formatter,
                "cannot connect to the host at `{socket}`: {reason} (03-contracts.md section 3.4)"
            ),
            ClientError::Status { path, status, body } => {
                write!(formatter, "the host answered {status} for `{path}`: {body}")
            }
            ClientError::TooLarge { path } => write!(
                formatter,
                "the host's answer for `{path}` exceeded {MAX_BODY_BYTES} bytes"
            ),
            ClientError::Decode { path, reason } => {
                write!(
                    formatter,
                    "cannot decode the host's answer for `{path}`: {reason}"
                )
            }
            ClientError::Transport { path, reason } => {
                write!(formatter, "the call to `{path}` failed: {reason}")
            }
            ClientError::Timeout { path } => write!(
                formatter,
                "the call to `{path}` did not finish within {} seconds",
                DEFAULT_TIMEOUT.as_secs()
            ),
            ClientError::NoHostSocket => formatter.write_str(
                "MT_HOST_SOCKET is not set, so the module cannot call the host (03-contracts.md \
                 section 3.1)",
            ),
        }
    }
}

impl std::error::Error for ClientError {}

/// An HTTP/1.1 over UDS caller for the host's internal API.
///
/// Cheap to clone (two `Arc`-free fields plus a `PathBuf`), and deliberately not
/// stored in a global: the config watcher owns one.
#[derive(Debug, Clone)]
pub struct InternalClient {
    socket: PathBuf,
    token: InternalToken,
    timeout: Duration,
}

impl InternalClient {
    /// Builds a client for the host socket with the module's internal token.
    #[must_use]
    pub fn new(socket: impl Into<PathBuf>, token: InternalToken) -> Self {
        Self {
            socket: socket.into(),
            token,
            timeout: DEFAULT_TIMEOUT,
        }
    }

    /// Builds a client from a context, or `None` when `MT_HOST_SOCKET` is unset.
    ///
    /// An unset host socket is not an error at construction time: a module may be
    /// mounted in-process by a unit test with no host at all.
    #[must_use]
    pub fn from_context(context: &crate::ModuleContext) -> Option<Self> {
        let socket = context.host_socket.clone()?;
        let mut client = Self::new(socket, context.internal_token.clone());
        if let Some(timeout) = context.internal_timeout {
            client.timeout = timeout;
        }
        Some(client)
    }

    /// The socket this client dials.
    #[must_use]
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// Overrides the per-call timeout.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// `GET path`, decoded from JSON.
    ///
    /// # Errors
    ///
    /// [`ClientError`] for every transport, status and decoding failure.
    pub async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, ClientError> {
        let body = self.get_raw(path).await?;
        serde_json::from_slice(&body).map_err(|error| ClientError::Decode {
            path: path.to_string(),
            reason: error.to_string(),
        })
    }

    /// `GET path`, returning the raw body.
    ///
    /// # Errors
    ///
    /// [`ClientError`] for every transport and status failure.
    pub async fn get_raw(&self, path: &str) -> Result<Vec<u8>, ClientError> {
        Ok(self.request("GET", path, None).await?.to_vec())
    }

    /// Opens `GET path` and returns the body as an [`EventStream`].
    ///
    /// This is the 03 §3.4 long connection (`/internal/events/subscribe`): it has
    /// **no** total timeout, because a subscription is meant to stay open. The
    /// connect and the handshake still fail fast, and the caller can drop the stream
    /// to hang up.
    ///
    /// # Errors
    ///
    /// [`ClientError`] when the connection, the handshake or the status fails.
    pub async fn stream(&self, path: &str) -> Result<EventStream, ClientError> {
        assert!(path.starts_with('/'), "internal paths are absolute: {path}");
        let stream = tokio::net::UnixStream::connect(&self.socket)
            .await
            .map_err(|error| ClientError::Connect {
                socket: self.socket.display().to_string(),
                reason: error.to_string(),
            })?;
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|error| ClientError::Transport {
                path: path.to_string(),
                reason: error.to_string(),
            })?;
        // The connection future drives the body frames; it lives as long as the
        // stream handle and is aborted when that is dropped.
        let task = tokio::spawn(async move {
            let _ = connection.await;
        });
        let request = hyper::Request::builder()
            .method("GET")
            .uri(path)
            .header(INTERNAL_TOKEN_HEADER, self.token.expose())
            .body(FullBody::from(Bytes::new()))
            .map_err(|error| ClientError::Transport {
                path: path.to_string(),
                reason: error.to_string(),
            })?;
        let response =
            sender
                .send_request(request)
                .await
                .map_err(|error| ClientError::Transport {
                    path: path.to_string(),
                    reason: error.to_string(),
                })?;
        if !response.status().is_success() {
            let status = response.status().as_u16();
            task.abort();
            return Err(ClientError::Status {
                path: path.to_string(),
                status,
                body: String::new(),
            });
        }
        Ok(EventStream {
            body: response.into_body(),
            task,
        })
    }

    /// `POST path` with an optional JSON body, returning the raw response.
    ///
    /// # Errors
    ///
    /// [`ClientError`] for every transport and status failure.
    pub async fn post_json(
        &self,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Result<Bytes, ClientError> {
        self.request("POST", path, body).await
    }

    /// The raw call, which both wrappers above use.
    async fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Result<Bytes, ClientError> {
        assert!(path.starts_with('/'), "internal paths are absolute: {path}");
        let payload = match &body {
            Some(value) => serde_json::to_vec(value).map_err(|error| ClientError::Decode {
                path: path.to_string(),
                reason: error.to_string(),
            })?,
            None => Vec::new(),
        };

        let call = async {
            let stream = tokio::net::UnixStream::connect(&self.socket)
                .await
                .map_err(|error| ClientError::Connect {
                    socket: self.socket.display().to_string(),
                    reason: error.to_string(),
                })?;
            let io = TokioIo::new(stream);
            let (mut sender, connection) = hyper::client::conn::http1::handshake(io)
                .await
                .map_err(|error| ClientError::Transport {
                    path: path.to_string(),
                    reason: error.to_string(),
                })?;
            // The connection future drives the response body; it must keep running
            // while the request is in flight, hence the spawn.
            let connection = tokio::spawn(connection);

            // A single request builder: the payload may be empty, and
            // `Full<Bytes>` handles both cases without a second code path.
            let request = hyper::Request::builder()
                .method(method)
                .uri(path)
                .header(INTERNAL_TOKEN_HEADER, self.token.expose())
                .header(hyper::header::CONTENT_TYPE, "application/json")
                // `Host` is required by HTTP/1.1 proxies but meaningless on a UDS;
                // the host's axum router does not read it, and sending a fabricated
                // hostname would only invite a spoofing question during review.
                .body(FullBody::from(Bytes::from(payload)))
                .map_err(|error| ClientError::Transport {
                    path: path.to_string(),
                    reason: error.to_string(),
                })?;

            let response =
                sender
                    .send_request(request)
                    .await
                    .map_err(|error| ClientError::Transport {
                        path: path.to_string(),
                        reason: error.to_string(),
                    })?;
            let status = response.status();

            let collected = http_body_util::Limited::new(response.into_body(), MAX_BODY_BYTES)
                .collect()
                .await;
            // The connection task is done once the body has been read.
            connection.abort();
            let bytes = match collected {
                Ok(collected) => collected.to_bytes(),
                Err(_) => {
                    return Err(ClientError::TooLarge {
                        path: path.to_string(),
                    })
                }
            };

            if !status.is_success() {
                let text = String::from_utf8_lossy(&bytes);
                return Err(ClientError::Status {
                    path: path.to_string(),
                    status: status.as_u16(),
                    body: text.chars().take(256).collect(),
                });
            }
            Ok(bytes)
        };

        match tokio::time::timeout(self.timeout, call).await {
            Ok(result) => result,
            Err(_) => Err(ClientError::Timeout {
                path: path.to_string(),
            }),
        }
    }
}

/// A long-lived NDJSON stream from the host (`/internal/events/subscribe`, 03 §3.4).
///
/// Wraps hyper's body so a subscriber does not depend on hyper directly, and holds
/// the connection task so dropping the stream hangs up.
pub struct EventStream {
    body: hyper::body::Incoming,
    task: tokio::task::JoinHandle<()>,
}

impl std::fmt::Debug for EventStream {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("EventStream")
            .field("finished", &self.task.is_finished())
            .finish()
    }
}

impl EventStream {
    /// The next chunk of bytes, or `None` at end of stream.
    ///
    /// Non-data frames (trailers) are skipped rather than reported as end of
    /// stream, because an HTTP/1.1 chunked response ends with one.
    ///
    /// # Errors
    ///
    /// [`ClientError::Transport`] when the connection breaks mid-stream.
    pub async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, ClientError> {
        loop {
            match self.body.frame().await {
                Some(Ok(frame)) => match frame.into_data() {
                    Ok(data) => return Ok(Some(data.to_vec())),
                    Err(_trailers) => continue,
                },
                Some(Err(error)) => {
                    return Err(ClientError::Transport {
                        path: "/internal/events/subscribe".to_string(),
                        reason: error.to_string(),
                    })
                }
                None => return Ok(None),
            }
        }
    }
}

impl Drop for EventStream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Reads an NDJSON stream, one JSON value per line.
///
/// 03 §3.4's `/internal/events/subscribe` is "长连接，NDJSON 流"; the config watcher
/// subscribes to `config.changed` and this is what parses the stream. Blank lines
/// are skipped so a keep-alive newline does not become a decode error.
#[derive(Debug, Default)]
pub struct LineReader {
    buffer: Vec<u8>,
}

impl LineReader {
    /// A reader with no buffered bytes.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds bytes, returning every complete line that became available.
    ///
    /// Lines are returned **without** the trailing newline and with `\r` stripped,
    /// so a CRLF stream and an LF stream behave the same.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buffer.extend_from_slice(chunk);
        let mut lines = Vec::new();
        let mut consumed = 0;
        while let Some(offset) = self.buffer[consumed..]
            .iter()
            .position(|byte| *byte == b'\n')
        {
            let end = consumed + offset;
            let mut line = self.buffer[consumed..end].to_vec();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            consumed = end + 1;
            let line = String::from_utf8_lossy(&line).into_owned();
            if !line.trim().is_empty() {
                lines.push(line);
            }
        }
        if consumed > 0 {
            self.buffer.drain(..consumed);
        }
        lines
    }

    /// Buffered bytes that do not yet form a line.
    #[must_use]
    pub fn pending(&self) -> &[u8] {
        &self.buffer
    }
}

/// A full in-memory body, so a POST can carry a JSON payload.
type FullBody = http_body_util::Full<Bytes>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_reader_handles_partial_crlf_and_blank_lines() {
        let mut reader = LineReader::new();
        assert!(reader.push(b"{\"a\":1}").is_empty());
        assert_eq!(reader.pending(), b"{\"a\":1}");
        let lines = reader.push(b"\r\n{\"b\":2}\n\n");
        assert_eq!(
            lines,
            vec!["{\"a\":1}".to_string(), "{\"b\":2}".to_string()]
        );
        assert_eq!(reader.pending(), b"");
        // A chunk boundary in the middle of a line.
        assert!(reader.push(b"{\"c\"").is_empty());
        let lines = reader.push(b":3}\n");
        assert_eq!(lines, vec!["{\"c\":3}".to_string()]);
    }

    #[test]
    fn error_codes_and_messages_name_the_operation() {
        assert_eq!(
            ClientError::Connect {
                socket: "/run/x".into(),
                reason: "ENOENT".into()
            }
            .code(),
            "connect"
        );
        let error = ClientError::Status {
            path: "/internal/config".into(),
            status: 500,
            body: "boom".into(),
        };
        assert_eq!(error.code(), "status");
        let text = error.to_string();
        assert!(text.contains("500"), "{text}");
        assert!(text.contains("/internal/config"), "{text}");
        assert!(text.contains("boom"), "{text}");
        assert_eq!(ClientError::NoHostSocket.code(), "no_host_socket");
        assert!(ClientError::NoHostSocket
            .to_string()
            .contains("MT_HOST_SOCKET"));
        assert_eq!(
            ClientError::TooLarge { path: "p".into() }.code(),
            "too_large"
        );
        assert_eq!(ClientError::Timeout { path: "p".into() }.code(), "timeout");
        assert_eq!(
            ClientError::Decode {
                path: "p".into(),
                reason: "r".into()
            }
            .code(),
            "decode"
        );
        assert_eq!(
            ClientError::Transport {
                path: "p".into(),
                reason: "r".into()
            }
            .code(),
            "transport"
        );
    }

    #[test]
    fn from_context_requires_a_host_socket() {
        let token = InternalToken::parse(
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        )
        .expect("valid");
        let context = crate::ModuleContext::new("demo", 1, token.clone());
        assert!(InternalClient::from_context(&context).is_none());
        let context = context.with_host_socket("/tmp/host.sock");
        let client = InternalClient::from_context(&context).expect("host socket set");
        assert_eq!(client.socket(), Path::new("/tmp/host.sock"));
        assert_eq!(
            client.with_timeout(Duration::from_secs(1)).timeout,
            Duration::from_secs(1)
        );
    }

    #[tokio::test]
    async fn a_missing_socket_is_reported_as_connect_not_a_panic() {
        let token = InternalToken::parse(
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        )
        .expect("valid");
        let client = InternalClient::new("/nonexistent/mediatree/host.sock", token);
        let error = client
            .get::<serde_json::Value>("/internal/config")
            .await
            .expect_err("no such socket");
        assert_eq!(error.code(), "connect");
    }
}
