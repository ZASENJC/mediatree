use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::Method;
use serde::{Deserialize, Serialize};
use storage_api::{
    BatchEntry, CmdRequest, CmdResponse, Fence, LeaseAcquire, LeaseGrant, LeaseRelease, LeaseRenew,
    Scope, BATCH_PATH, CMD_PREFIX,
};
use tokio::sync::{watch, OwnedMutexGuard};
use tokio::time::Instant;

use crate::client::{ClientError, InternalClient};
use crate::context::ModuleContext;

/// 命令的默认期限，要覆盖大批量提交和维护窗口前的排队。
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const LEASE_TTL: Duration = Duration::from_secs(30);
/// storaged 暂停写入（例如恢复备份）或排队已满时，一条命令最多等这么久。
const PATIENCE: Duration = Duration::from_secs(20);
const FIRST_RETRY: Duration = Duration::from_millis(100);
const LONGEST_RETRY: Duration = Duration::from_secs(2);

/// storaged 调用失败的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageError {
    /// 连不上、中途断开、超时或没有配置。请求可能已经执行，重试前要确认命令是幂等的。
    Unavailable {
        /// 供日志使用的原因。
        reason: String,
    },
    /// storaged 拒绝了命令。
    Rejected {
        /// HTTP 状态码。
        status: u16,
        /// 错误码，对应 [`storage_api::ErrorCode::as_str`]。
        code: String,
        /// 供日志使用的说明。
        message: String,
    },
    /// 等待期内没有拿到租约：另一个写者还在处理同一个范围。
    LeaseBusy {
        /// 租约范围。
        scope: String,
    },
    /// 租约过期或被接管，手上的写入已经无效。
    LeaseLost {
        /// 租约范围。
        scope: String,
    },
}

impl StorageError {
    /// 错误码。
    #[must_use]
    pub fn code(&self) -> &str {
        match self {
            StorageError::Unavailable { .. } => "storage_unavailable",
            StorageError::Rejected { code, .. } => code,
            StorageError::LeaseBusy { .. } => "lease_busy",
            StorageError::LeaseLost { .. } => "lease_lost",
        }
    }

    /// storaged 暂停写入或排队已满。命令没有执行，稍后重试是安全的。
    #[must_use]
    pub fn is_transient(&self) -> bool {
        matches!(self.code(), "busy" | "maintenance_in_progress")
    }

    fn unavailable(reason: impl ToString) -> Self {
        StorageError::Unavailable {
            reason: reason.to_string(),
        }
    }
}

impl std::fmt::Display for StorageError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StorageError::Unavailable { reason } => {
                write!(formatter, "storaged is unavailable: {reason}")
            }
            StorageError::Rejected {
                status,
                code,
                message,
            } => write!(formatter, "storaged answered {status} {code}: {message}"),
            StorageError::LeaseBusy { scope } => write!(formatter, "lease `{scope}` is busy"),
            StorageError::LeaseLost { scope } => write!(formatter, "lease `{scope}` was lost"),
        }
    }
}

impl std::error::Error for StorageError {}

/// 唯一写者 storaged 的客户端。
#[derive(Debug, Clone)]
pub struct StorageClient {
    client: Option<InternalClient>,
    holder: Arc<str>,
    lease_ttl: Duration,
    /// 同一进程内按范围排队：storaged 的 `lease.acquire` 会直接接管在世的租约。
    scopes: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
}

impl StorageClient {
    pub(crate) fn new(context: &ModuleContext) -> Self {
        let client = context.storaged_socket.as_ref().map(|socket| {
            InternalClient::for_module(socket, context)
                .with_timeout(context.internal_timeout.unwrap_or(COMMAND_TIMEOUT))
        });
        Self {
            client,
            holder: context.identity().into(),
            lease_ttl: LEASE_TTL,
            scopes: Arc::default(),
        }
    }

    /// 是否配置了 storaged。
    #[must_use]
    pub fn is_configured(&self) -> bool {
        self.client.is_some()
    }

    /// 改租约时长（默认 30 秒，storaged 允许 1 秒到 10 分钟），每三分之一时长续租一次。
    #[must_use]
    pub fn with_lease_ttl(mut self, ttl: Duration) -> Self {
        self.lease_ttl = ttl;
        self
    }

    /// 执行一条不需要租约的命令。storaged 暂停写入或忙时退避重试，最多等 20 秒。
    ///
    /// `name` 优先用 `CommandName::X.as_str()`，拼错会在编译期发现。
    pub async fn command(
        &self,
        name: &str,
        args: impl Serialize,
    ) -> Result<CmdResponse, StorageError> {
        let args = to_args(args)?;
        retry(|| self.command_once(name, &args)).await
    }

    async fn command_once(
        &self,
        name: &str,
        args: &impl Serialize,
    ) -> Result<CmdResponse, StorageError> {
        let request = CmdRequest::unfenced(to_args(args)?);
        self.post(&format!("{CMD_PREFIX}{name}"), &request).await
    }

    /// 在同一个事务里执行多条命令，全部成功或全部回滚；超过 200 条时 storaged 会分批提交。
    pub async fn batch(&self, entries: Vec<BatchEntry>) -> Result<Vec<CmdResponse>, StorageError> {
        #[derive(Deserialize)]
        struct Answer {
            responses: Vec<CmdResponse>,
        }
        let answer: Answer = retry(|| self.post(BATCH_PATH, &entries)).await?;
        Ok(answer.responses)
    }

    /// 不需要租约的批量条目。
    pub fn entry(name: &str, args: impl Serialize) -> Result<BatchEntry, StorageError> {
        Ok(BatchEntry {
            name: name.to_owned(),
            scope: None,
            fence: None,
            args: to_args(args)?,
        })
    }

    /// 持有租约执行 `work`。
    ///
    /// - 最多等 `wait` 拿租约，拿不到返回 [`StorageError::LeaseBusy`]；`Duration::ZERO` 表示不等。
    /// - 期间自动续租；租约丢失时立即丢弃 `work`，返回 [`StorageError::LeaseLost`]。
    /// - `work` 结束、出错，或者外层 future 被取消时都会释放租约。
    pub async fn with_lease<T, E, F, Fut>(
        &self,
        scope: &Scope,
        wait: Duration,
        work: F,
    ) -> Result<T, E>
    where
        F: FnOnce(Lease) -> Fut,
        Fut: Future<Output = Result<T, E>>,
        E: From<StorageError>,
    {
        let deadline = Instant::now() + wait;
        let turn = self.take_turn(scope, deadline).await?;
        let fence = self.acquire(scope, deadline).await?;
        let lease = Lease {
            storage: self.clone(),
            scope: scope.clone(),
            fence,
            lost: Arc::new(watch::channel(false).0),
        };
        let mut guard = LeaseGuard {
            renewal: tokio::spawn(renew(lease.clone())),
            lease: Some(lease.clone()),
            _turn: turn,
        };
        let mut lost = lease.lost.subscribe();
        let result = tokio::select! {
            biased;
            _ = lost.wait_for(|lost| *lost) => Err(lease.lost_error().into()),
            result = work(lease.clone()) => result,
        };
        guard.finish().await;
        result
    }

    async fn take_turn(
        &self,
        scope: &Scope,
        deadline: Instant,
    ) -> Result<OwnedMutexGuard<()>, StorageError> {
        let turn = Arc::clone(
            crate::lock(&self.scopes)
                .entry(scope.as_str().to_owned())
                .or_default(),
        );
        if let Ok(guard) = Arc::clone(&turn).try_lock_owned() {
            return Ok(guard);
        }
        tokio::time::timeout_at(deadline, turn.lock_owned())
            .await
            .map_err(|_| StorageError::LeaseBusy {
                scope: scope.as_str().to_owned(),
            })
    }

    async fn acquire(&self, scope: &Scope, deadline: Instant) -> Result<Fence, StorageError> {
        let request = LeaseAcquire {
            scope: scope.as_str().to_owned(),
            holder: self.holder.to_string(),
            ttl_ms: self.lease_ttl.as_millis() as u64,
        };
        let mut backoff = Backoff::until(deadline);
        loop {
            match self.command_once("lease.acquire", &request).await {
                Ok(response) => {
                    let grant: LeaseGrant = serde_json::from_value(response.result)
                        .map_err(StorageError::unavailable)?;
                    return Ok(grant.fence);
                }
                Err(error) if error.is_transient() || error.code() == "lease_held" => {
                    if !backoff.wait().await {
                        return Err(StorageError::LeaseBusy {
                            scope: request.scope,
                        });
                    }
                }
                Err(error) => return Err(error),
            }
        }
    }

    async fn post<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: &impl Serialize,
    ) -> Result<T, StorageError> {
        let client = self
            .client
            .as_ref()
            .ok_or_else(|| StorageError::unavailable("MT_STORAGED_SOCKET is not set"))?;
        match client.json(Method::POST, path, Some(body)).await {
            Ok(answer) => Ok(answer),
            Err(ClientError::Status {
                status, code, body, ..
            }) if !code.is_empty() => Err(StorageError::Rejected {
                status,
                code,
                message: body,
            }),
            Err(error) => Err(StorageError::unavailable(error)),
        }
    }
}

fn to_args(args: impl Serialize) -> Result<serde_json::Value, StorageError> {
    serde_json::to_value(args).map_err(|error| StorageError::Rejected {
        status: 400,
        code: "invalid_arguments".to_owned(),
        message: error.to_string(),
    })
}

/// 一份在世的租约。通过它发出的命令自动带上 `scope` 与 `fence`。
#[derive(Debug, Clone)]
pub struct Lease {
    storage: StorageClient,
    scope: Scope,
    fence: Fence,
    lost: Arc<watch::Sender<bool>>,
}

impl Lease {
    /// 租约范围。
    #[must_use]
    pub fn scope(&self) -> &Scope {
        &self.scope
    }

    /// 当前的 fence。
    #[must_use]
    pub fn fence(&self) -> Fence {
        self.fence
    }

    /// 执行一条需要租约的命令，重试规则同 [`StorageClient::command`]。
    pub async fn command(
        &self,
        name: &str,
        args: impl Serialize,
    ) -> Result<CmdResponse, StorageError> {
        let request = CmdRequest::fenced(self.scope.clone(), self.fence, to_args(args)?);
        let path = format!("{CMD_PREFIX}{name}");
        self.settle(retry(|| self.storage.post(&path, &request)))
            .await
    }

    /// 需要租约的批量条目。
    pub fn entry(&self, name: &str, args: impl Serialize) -> Result<BatchEntry, StorageError> {
        Ok(BatchEntry {
            scope: Some(self.scope.as_str().to_owned()),
            fence: Some(self.fence),
            ..StorageClient::entry(name, args)?
        })
    }

    /// 同 [`StorageClient::batch`]，条目用 [`Lease::entry`] 构造。
    pub async fn batch(&self, entries: Vec<BatchEntry>) -> Result<Vec<CmdResponse>, StorageError> {
        self.settle(self.storage.batch(entries)).await
    }

    fn lost_error(&self) -> StorageError {
        StorageError::LeaseLost {
            scope: self.scope.as_str().to_owned(),
        }
    }

    /// 租约失效时让 `with_lease` 立即丢弃整个闭包。
    async fn settle<T>(
        &self,
        sent: impl Future<Output = Result<T, StorageError>>,
    ) -> Result<T, StorageError> {
        match sent.await {
            Err(error) if is_lost(error.code()) => {
                self.lost.send_replace(true);
                Err(self.lost_error())
            }
            other => other,
        }
    }
}

/// 重试 storaged 没有执行的命令，直到成功、出现其他错误，或等满 [`PATIENCE`]。
async fn retry<T, Fut>(send: impl Fn() -> Fut) -> Result<T, StorageError>
where
    Fut: Future<Output = Result<T, StorageError>>,
{
    let mut backoff = Backoff::until(Instant::now() + PATIENCE);
    loop {
        match send().await {
            Err(error) if error.is_transient() && backoff.wait().await => {}
            other => return other,
        }
    }
}

struct Backoff {
    deadline: Instant,
    delay: Duration,
}

impl Backoff {
    fn until(deadline: Instant) -> Self {
        Self {
            deadline,
            delay: FIRST_RETRY,
        }
    }

    /// 等到下一次重试；会超过期限时不等，返回 `false`。
    async fn wait(&mut self) -> bool {
        if Instant::now() + self.delay > self.deadline {
            return false;
        }
        tokio::time::sleep(self.delay).await;
        self.delay = (self.delay * 2).min(LONGEST_RETRY);
        true
    }
}

fn is_lost(code: &str) -> bool {
    matches!(code, "stale_fence" | "lease_expired" | "lease_not_held")
}

/// 每三分之一时长续租；storaged 暂时连不上时继续重试，直到租约本身过期。
async fn renew(lease: Lease) {
    let ttl = lease.storage.lease_ttl;
    let mut expires = Instant::now() + ttl;
    let mut delay = ttl / 3;
    let request = LeaseRenew {
        scope: lease.scope.as_str().to_owned(),
        fence: lease.fence,
        ttl_ms: ttl.as_millis() as u64,
    };
    loop {
        tokio::time::sleep(delay).await;
        let sent = Instant::now();
        let call = lease.storage.command_once("lease.renew", &request);
        match tokio::time::timeout_at(expires, call).await {
            Ok(Ok(_)) => {
                expires = sent + ttl;
                delay = ttl / 3;
            }
            Ok(Err(error)) if !is_lost(error.code()) && Instant::now() < expires => {
                delay = ttl / 20;
            }
            outcome => {
                tracing::warn!(scope = %lease.scope, ?outcome, "lost a storage lease");
                lease.lost.send_replace(true);
                return;
            }
        }
    }
}

struct LeaseGuard {
    renewal: tokio::task::JoinHandle<()>,
    lease: Option<Lease>,
    _turn: OwnedMutexGuard<()>,
}

impl LeaseGuard {
    async fn finish(&mut self) {
        self.renewal.abort();
        if let Some(lease) = self.lease.clone() {
            release(&lease).await;
            self.lease = None;
        }
    }
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        self.renewal.abort();
        let Some(lease) = self.lease.take() else {
            return;
        };
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move { release(&lease).await });
        }
    }
}

async fn release(lease: &Lease) {
    if *lease.lost.borrow() {
        return;
    }
    let request = LeaseRelease {
        scope: lease.scope.as_str().to_owned(),
        fence: lease.fence,
    };
    if let Err(error) = lease.storage.command_once("lease.release", &request).await {
        // 不影响结果：到期后自动失效。
        tracing::warn!(scope = %lease.scope, %error, "could not release a storage lease");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_paused_storage_is_retried_with_growing_delays_up_to_the_limit() {
        let started = Instant::now();
        let attempts = Mutex::new(Vec::new());
        let result: Result<(), _> = retry(|| {
            crate::lock(&attempts).push(started.elapsed().as_millis());
            std::future::ready(Err(StorageError::Rejected {
                status: 409,
                code: "maintenance_in_progress".to_owned(),
                message: String::new(),
            }))
        })
        .await;
        assert!(result.unwrap_err().is_transient());
        assert!(started.elapsed() <= PATIENCE);
        let attempts = attempts.into_inner().unwrap();
        assert_eq!(attempts[..6], [0, 100, 300, 700, 1500, 3100]);
        assert_eq!(attempts.last(), Some(&19_100));
    }

    #[tokio::test(start_paused = true)]
    async fn other_failures_are_not_retried() {
        for code in ["conflict", "sqlite_error", "lease_held"] {
            let attempts = Mutex::new(0);
            let result: Result<(), _> = retry(|| {
                *crate::lock(&attempts) += 1;
                std::future::ready(Err(StorageError::Rejected {
                    status: 409,
                    code: code.to_owned(),
                    message: String::new(),
                }))
            })
            .await;
            assert_eq!(result.unwrap_err().code(), code);
            assert_eq!(attempts.into_inner().unwrap(), 1);
        }
    }
}
