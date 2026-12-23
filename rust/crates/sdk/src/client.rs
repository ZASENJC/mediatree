//! 模块访问 host、storaged 和其他模块的 HTTP/1.1 over UDS 客户端。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::response::Response;
use http_body_util::{BodyExt as _, Limited};
use hyper::body::Bytes;
use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::headers::{INTERNAL_TOKEN_HEADER, MODULE_HEADER};
use crate::pool::{SendError, UdsPool};
use crate::token::InternalToken;

/// 单个响应体的上限，与 storaged 的请求体上限一致。
pub const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

/// 默认的单次调用期限。
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

/// 内部调用失败的原因。任何变体都不含令牌。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientError {
    /// 连不上对端，请求没有发出。
    Connect {
        /// 目标 socket。
        socket: String,
        /// 系统错误。
        reason: String,
    },
    /// 对端返回了非 2xx。
    Status {
        /// 请求路径。
        path: String,
        /// 状态码。
        status: u16,
        /// 错误体里的 `code`（没有则为空串）。
        code: String,
        /// 错误体开头的一段。
        body: String,
    },
    /// 响应体超过 [`MAX_BODY_BYTES`]。
    TooLarge {
        /// 请求路径。
        path: String,
    },
    /// 响应不是预期的 JSON。
    Decode {
        /// 请求路径。
        path: String,
        /// 解析错误。
        reason: String,
    },
    /// 请求已发出，但连接中断。对端可能已经执行。
    Transport {
        /// 请求路径。
        path: String,
        /// 底层错误。
        reason: String,
    },
    /// 超过期限。对端可能已经执行。
    Timeout {
        /// 请求路径。
        path: String,
    },
    /// 没有配置 `MT_HOST_SOCKET`。
    NoHostSocket,
}

impl ClientError {
    /// 稳定的错误分类。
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

    /// 对端错误体里的 `code`，例如 `task_finished`、`stale_generation`。
    #[must_use]
    pub fn remote_code(&self) -> Option<&str> {
        match self {
            ClientError::Status { code, .. } if !code.is_empty() => Some(code),
            _ => None,
        }
    }

    /// 对端认定本进程已被新代次取代，继续重试没有意义。
    #[must_use]
    pub fn is_stale_generation(&self) -> bool {
        self.remote_code() == Some("stale_generation")
    }

    fn from_status(path: &str, status: StatusCode, body: &[u8]) -> Self {
        let code = serde_json::from_slice::<serde_json::Value>(body)
            .ok()
            .and_then(|value| value.get("code")?.as_str().map(str::to_owned))
            .unwrap_or_default();
        ClientError::Status {
            path: path.to_owned(),
            status: status.as_u16(),
            code,
            body: String::from_utf8_lossy(body).chars().take(256).collect(),
        }
    }
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::Connect { socket, reason } => {
                write!(formatter, "cannot connect to `{socket}`: {reason}")
            }
            ClientError::Status {
                path, status, body, ..
            } => write!(formatter, "`{path}` answered {status}: {body}"),
            ClientError::TooLarge { path } => write!(
                formatter,
                "the answer for `{path}` exceeded {MAX_BODY_BYTES} bytes"
            ),
            ClientError::Decode { path, reason } => {
                write!(formatter, "cannot decode the answer for `{path}`: {reason}")
            }
            ClientError::Transport { path, reason } => {
                write!(formatter, "the call to `{path}` failed: {reason}")
            }
            ClientError::Timeout { path } => {
                write!(formatter, "the call to `{path}` timed out")
            }
            ClientError::NoHostSocket => {
                formatter.write_str("MT_HOST_SOCKET is not set, so the module cannot call the host")
            }
        }
    }
}

impl std::error::Error for ClientError {}

/// 到一个 UDS 端点的客户端。克隆后共用连接池。
#[derive(Debug, Clone)]
pub struct InternalClient {
    pool: Arc<UdsPool>,
    token: InternalToken,
    identity: Option<Arc<str>>,
    timeout: Duration,
}

impl InternalClient {
    /// 新建客户端。socket 不存在时，错误在第一次调用时报告。
    #[must_use]
    pub fn new(socket: impl AsRef<Path>, token: InternalToken) -> Self {
        Self {
            pool: UdsPool::new(socket.as_ref().to_path_buf()),
            token,
            identity: None,
            timeout: DEFAULT_TIMEOUT,
        }
    }

    /// 到 host 的客户端；没有 `MT_HOST_SOCKET` 时为 `None`。
    #[must_use]
    pub fn from_context(context: &crate::ModuleContext) -> Option<Self> {
        let socket = context.host_socket.as_ref()?;
        Some(Self::for_module(socket, context))
    }

    /// 以本模块身份（`X-MT-Module` 加本代次令牌）访问 `socket`。
    #[must_use]
    pub(crate) fn for_module(socket: &Path, context: &crate::ModuleContext) -> Self {
        let client =
            Self::new(socket, context.internal_token.clone()).with_identity(context.identity());
        match context.internal_timeout {
            Some(timeout) => client.with_timeout(timeout),
            None => client,
        }
    }

    /// 出示的调用者身份 `P@g`。
    #[must_use]
    pub fn with_identity(mut self, identity: impl Into<Arc<str>>) -> Self {
        self.identity = Some(identity.into());
        self
    }

    /// 改单次调用的期限。
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// 目标 socket。
    #[must_use]
    pub fn socket(&self) -> &Path {
        self.pool.socket()
    }

    /// `GET` 并解析 JSON。
    pub async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, ClientError> {
        self.json(Method::GET, path, None::<&()>).await
    }

    /// `GET`，返回原始响应体。
    pub async fn get_raw(&self, path: &str) -> Result<Vec<u8>, ClientError> {
        Ok(self.bytes(Method::GET, path, Vec::new()).await?.to_vec())
    }

    /// `POST` 一个可选的 JSON 体，返回原始响应体。
    pub async fn post_json(
        &self,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Result<Bytes, ClientError> {
        let payload = body.map_or_else(Vec::new, |value| value.to_string().into_bytes());
        self.bytes(Method::POST, path, payload).await
    }

    /// 发送可选的 JSON 体并解析 JSON 响应；非 2xx 是 [`ClientError::Status`]。
    pub async fn json<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&impl Serialize>,
    ) -> Result<T, ClientError> {
        let decode = |error: serde_json::Error| ClientError::Decode {
            path: path.to_owned(),
            reason: error.to_string(),
        };
        let payload = match body {
            Some(body) => serde_json::to_vec(body).map_err(decode)?,
            None => Vec::new(),
        };
        let answer = self.bytes(method, path, payload).await?;
        serde_json::from_slice(&answer).map_err(decode)
    }

    /// 发送任意请求并返回流式响应，不检查状态码。期限只管到响应头为止。
    pub async fn send(&self, request: Request) -> Result<Response, ClientError> {
        let path = request.uri().path().to_owned();
        self.try_send(request).await.map_err(|error| match error {
            Some(SendError::Connect { reason, .. }) => ClientError::Connect {
                socket: self.socket().display().to_string(),
                reason,
            },
            Some(SendError::Transport { reason }) => ClientError::Transport { path, reason },
            None => ClientError::Timeout { path },
        })
    }

    /// 同 [`InternalClient::send`]，但连不上时交还请求；`None` 表示超时。
    pub(crate) async fn try_send(
        &self,
        mut request: Request,
    ) -> Result<Response, Option<SendError>> {
        let headers = request.headers_mut();
        let token = HeaderValue::from_str(self.token.expose()).expect("a hex token is a header");
        headers.insert(INTERNAL_TOKEN_HEADER, token);
        if let Some(identity) = &self.identity {
            if let Ok(identity) = HeaderValue::from_str(identity) {
                headers.insert(MODULE_HEADER, identity);
            }
        }
        headers.insert(header::HOST, HeaderValue::from_static("mediatree"));
        match tokio::time::timeout(self.timeout, self.pool.send(request)).await {
            Ok(result) => result.map_err(Some),
            Err(_) => Err(None),
        }
    }

    /// 打开一个长连接的行分隔流。
    pub async fn stream(&self, path: &str) -> Result<EventStream, ClientError> {
        let response = self.send(build(Method::GET, path, Vec::new())?).await?;
        let status = response.status();
        if !status.is_success() {
            let body = self.collect(path, response).await?;
            return Err(ClientError::from_status(path, status, &body));
        }
        Ok(EventStream {
            path: path.to_owned(),
            body: response.into_body(),
        })
    }

    async fn bytes(
        &self,
        method: Method,
        path: &str,
        payload: Vec<u8>,
    ) -> Result<Bytes, ClientError> {
        let response = self.send(build(method, path, payload)?).await?;
        let status = response.status();
        let body = self.collect(path, response).await?;
        if status.is_success() {
            Ok(body)
        } else {
            Err(ClientError::from_status(path, status, &body))
        }
    }

    async fn collect(&self, path: &str, response: Response) -> Result<Bytes, ClientError> {
        let body = Limited::new(response.into_body(), MAX_BODY_BYTES).collect();
        match tokio::time::timeout(self.timeout, body).await {
            Ok(Ok(collected)) => Ok(collected.to_bytes()),
            Ok(Err(error)) if error.is::<http_body_util::LengthLimitError>() => {
                Err(ClientError::TooLarge {
                    path: path.to_owned(),
                })
            }
            Ok(Err(error)) => Err(ClientError::Transport {
                path: path.to_owned(),
                reason: error.to_string(),
            }),
            Err(_) => Err(ClientError::Timeout {
                path: path.to_owned(),
            }),
        }
    }
}

fn build(method: Method, path: &str, payload: Vec<u8>) -> Result<Request, ClientError> {
    Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(payload))
        .map_err(|error| ClientError::Transport {
            path: path.to_owned(),
            reason: error.to_string(),
        })
}

/// 一个打开的流式响应；丢弃即断开。
#[derive(Debug)]
pub struct EventStream {
    path: String,
    body: Body,
}

impl EventStream {
    /// 下一块数据；`None` 表示对端正常结束。
    pub async fn next_chunk(&mut self) -> Result<Option<Bytes>, ClientError> {
        loop {
            match self.body.frame().await {
                Some(Ok(frame)) => {
                    if let Ok(data) = frame.into_data() {
                        return Ok(Some(data));
                    }
                }
                Some(Err(error)) => {
                    return Err(ClientError::Transport {
                        path: self.path.clone(),
                        reason: error.to_string(),
                    })
                }
                None => return Ok(None),
            }
        }
    }
}

/// 把任意切分的字节块还原成行，跳过空行（心跳）。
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
            code: "stale_generation".into(),
            body: "boom".into(),
        };
        assert!(error.is_stale_generation());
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
