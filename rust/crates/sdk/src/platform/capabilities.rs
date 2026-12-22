use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::Request;
use axum::http::HeaderValue;
use axum::response::Response;
use serde::Deserialize;
use tokio::time::Instant;

use super::Host;
use crate::client::{ClientError, InternalClient};
use crate::headers::{AUTH_HEADER, GENERATION_HEADER};
use crate::pool::SendError;
use crate::token::InternalToken;

const RESOLVE_PATH: &str = "/internal/capabilities/resolve";
const CACHE_TTL: Duration = Duration::from_secs(2);
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// 调用其他模块失败的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapabilityError {
    /// 目标模块没有运行，或者正在切换。可选依赖应当降级，不要当成 500。
    Unavailable {
        /// 能力名。
        capability: String,
        /// 供日志使用的原因。
        reason: String,
    },
    /// 清单 `requires` 没有声明这个能力，属于代码错误。
    NotDeclared {
        /// 能力名。
        capability: String,
    },
    /// 请求已发出，但没有在期限内拿到响应头，或者连接中断。目标可能已经执行。
    Interrupted {
        /// 能力名。
        capability: String,
        /// 供日志使用的原因。
        reason: String,
    },
    /// 向 host 解析能力失败。
    Host(ClientError),
}

impl CapabilityError {
    /// 稳定的错误分类。
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            CapabilityError::Unavailable { .. } => "capability_unavailable",
            CapabilityError::NotDeclared { .. } => "capability_not_declared",
            CapabilityError::Interrupted { .. } => "capability_interrupted",
            CapabilityError::Host(_) => "host_unavailable",
        }
    }
}

impl std::fmt::Display for CapabilityError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CapabilityError::Unavailable { capability, reason } => {
                write!(formatter, "`{capability}` is unavailable: {reason}")
            }
            CapabilityError::NotDeclared { capability } => {
                write!(formatter, "module.json does not require `{capability}`")
            }
            CapabilityError::Interrupted { capability, reason } => {
                write!(formatter, "the call to `{capability}` broke off: {reason}")
            }
            CapabilityError::Host(error) => write!(formatter, "cannot resolve: {error}"),
        }
    }
}

impl std::error::Error for CapabilityError {}

#[derive(Debug, Clone)]
struct Target {
    client: InternalClient,
    generation: u64,
    resolved_at: Instant,
}

/// 其他模块提供的能力。
#[derive(Debug, Clone)]
pub struct Capabilities {
    host: Host,
    identity: Arc<str>,
    timeout: Duration,
    targets: Arc<Mutex<HashMap<String, Target>>>,
}

impl Capabilities {
    pub(crate) fn new(host: Host, identity: String) -> Self {
        Self {
            host,
            identity: identity.into(),
            timeout: DEFAULT_TIMEOUT,
            targets: Arc::default(),
        }
    }

    /// 改等待响应头的期限（默认 30 秒）。响应体不限时。
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// 把请求转发给提供 `capability` 的模块，请求体与响应体都是流式的。
    ///
    /// 请求的路径是目标模块注册的 `/internal/…` 或业务路由；令牌与身份头由这里填写，
    /// `X-MT-Auth` 缺省为 `app`。目标返回的非 2xx 状态原样交给调用者。
    pub async fn call(
        &self,
        capability: &str,
        request: Request,
    ) -> Result<Response, CapabilityError> {
        let mut request = request;
        request
            .headers_mut()
            .entry(AUTH_HEADER)
            .or_insert(HeaderValue::from_static("app"));
        let cached = self.cached(capability);
        let mut fresh = cached.is_none();
        let mut target = match cached {
            Some(target) => target,
            None => self.resolve(capability).await?,
        };
        loop {
            request
                .headers_mut()
                .insert(GENERATION_HEADER, HeaderValue::from(target.generation));
            let client = target.client.clone().with_timeout(self.timeout);
            match client.try_send(request).await {
                Ok(response) => return Ok(response),
                // 缓存的地址可能属于刚退出的代次；请求还没发出，重新解析后再试一次。
                Err(Some(SendError::Connect {
                    request: unsent, ..
                })) if !fresh => {
                    crate::lock(&self.targets).remove(capability);
                    request = *unsent;
                    target = self.resolve(capability).await?;
                    fresh = true;
                }
                Err(Some(SendError::Connect { reason, .. })) => {
                    crate::lock(&self.targets).remove(capability);
                    return Err(CapabilityError::Unavailable {
                        capability: capability.to_owned(),
                        reason,
                    });
                }
                Err(Some(SendError::Transport { reason })) => {
                    return Err(CapabilityError::Interrupted {
                        capability: capability.to_owned(),
                        reason,
                    })
                }
                Err(None) => {
                    return Err(CapabilityError::Interrupted {
                        capability: capability.to_owned(),
                        reason: "timed out".to_owned(),
                    })
                }
            }
        }
    }

    /// 能力当前是否可用，用于在界面上标出降级。
    pub async fn is_available(&self, capability: &str) -> bool {
        self.cached(capability).is_some() || self.resolve(capability).await.is_ok()
    }

    fn cached(&self, capability: &str) -> Option<Target> {
        crate::lock(&self.targets)
            .get(capability)
            .filter(|target| target.resolved_at.elapsed() < CACHE_TTL)
            .cloned()
    }

    async fn resolve(&self, capability: &str) -> Result<Target, CapabilityError> {
        #[derive(Deserialize)]
        struct Answer {
            available: bool,
            generation: Option<u64>,
            socket: Option<String>,
            token: Option<String>,
        }
        let path = format!(
            "{RESOLVE_PATH}?capability={}",
            crate::web::percent_encode(capability)
        );
        let host = self.host.client().map_err(CapabilityError::Host)?;
        let answer: Answer = host.get(&path).await.map_err(|error| {
            if error.remote_code() == Some("capability_not_declared") {
                CapabilityError::NotDeclared {
                    capability: capability.to_owned(),
                }
            } else {
                CapabilityError::Host(error)
            }
        })?;
        let unavailable = |reason: &str| CapabilityError::Unavailable {
            capability: capability.to_owned(),
            reason: reason.to_owned(),
        };
        let (true, Some(generation), Some(socket), Some(token)) = (
            answer.available,
            answer.generation,
            answer.socket,
            answer.token,
        ) else {
            return Err(unavailable("no running provider"));
        };
        let token =
            InternalToken::parse(&token).map_err(|_| unavailable("the host sent a bad token"))?;
        let mut targets = crate::lock(&self.targets);
        // 同一代次继续用原来的连接池。
        let client = match targets.get(capability) {
            Some(old) if old.client.socket() == std::path::Path::new(&socket) => old.client.clone(),
            _ => InternalClient::new(socket, token).with_identity(Arc::clone(&self.identity)),
        };
        let target = Target {
            client,
            generation,
            resolved_at: Instant::now(),
        };
        targets.insert(capability.to_owned(), target.clone());
        Ok(target)
    }
}
