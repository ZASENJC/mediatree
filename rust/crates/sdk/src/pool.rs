//! 一个 UDS 端点的 HTTP/1.1 连接池。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::Request;
use axum::response::Response;
use hyper::client::conn::http1::{handshake, SendRequest};
use hyper_util::rt::TokioIo;

const MAX_IDLE: usize = 8;

/// 发送失败。`Connect` 表示请求还没有发出，原样交还，可以安全重发。
pub(crate) enum SendError {
    Connect {
        reason: String,
        request: Box<Request>,
    },
    Transport {
        reason: String,
    },
}

#[derive(Debug)]
pub(crate) struct UdsPool {
    socket: PathBuf,
    idle: Mutex<Vec<SendRequest<Body>>>,
}

impl UdsPool {
    pub(crate) fn new(socket: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            socket,
            idle: Mutex::new(Vec::new()),
        })
    }

    pub(crate) fn socket(&self) -> &Path {
        &self.socket
    }

    /// 发送请求，返回响应头和流式响应体。
    pub(crate) async fn send(
        self: &Arc<Self>,
        mut request: Request,
    ) -> Result<Response, SendError> {
        while let Some(mut sender) = self.take_idle() {
            match sender.try_send_request(request).await {
                Ok(response) => return Ok(self.recycle(sender, response)),
                // 对端在空闲期关掉了连接，请求没有写出去，换一条连接。
                Err(mut error) => match error.take_message() {
                    Some(unsent) => request = unsent,
                    None => return Err(transport(error.into_error())),
                },
            }
        }
        let stream = match connect(&self.socket).await {
            Ok(stream) => stream,
            Err(reason) => {
                return Err(SendError::Connect {
                    reason,
                    request: Box::new(request),
                })
            }
        };
        let (mut sender, connection) = handshake(TokioIo::new(stream)).await.map_err(transport)?;
        tokio::spawn(async move {
            // 连接错误会从 `send_request` 或响应体里报告给调用方。
            let _ = connection.await;
        });
        let response = sender.send_request(request).await.map_err(transport)?;
        Ok(self.recycle(sender, response))
    }

    fn take_idle(&self) -> Option<SendRequest<Body>> {
        let mut idle = crate::lock(&self.idle);
        while let Some(sender) = idle.pop() {
            if sender.is_ready() {
                return Some(sender);
            }
        }
        None
    }

    /// 响应体读完后连接才能复用；没读完就丢弃响应时 `ready` 报错，连接随之关闭。
    fn recycle(
        self: &Arc<Self>,
        mut sender: SendRequest<Body>,
        response: hyper::Response<hyper::body::Incoming>,
    ) -> Response {
        let pool = Arc::downgrade(self);
        tokio::spawn(async move {
            if sender.ready().await.is_ok() {
                if let Some(pool) = pool.upgrade() {
                    let mut idle = crate::lock(&pool.idle);
                    if idle.len() < MAX_IDLE {
                        idle.push(sender);
                    }
                }
            }
        });
        response.map(Body::new)
    }
}

async fn connect(socket: &Path) -> Result<tokio::net::UnixStream, String> {
    let endpoint = mt_ipc::Endpoint::new(socket).map_err(|error| error.to_string())?;
    mt_ipc::connect_async(&endpoint)
        .await
        .map_err(|error| error.to_string())
}

fn transport(error: hyper::Error) -> SendError {
    SendError::Transport {
        reason: error.to_string(),
    }
}
