//! 对 storaged 的 `admin.*` 调用，都在这个文件里。

use std::path::Path;
use std::time::Duration;

use axum::http::Method;
use sdk::{ClientError, InternalClient, ModuleContext};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use storage_api::{CmdRequest, SnapshotReport, CMD_PREFIX};
use tokio::time::Instant;

use crate::refusal::Refusal;

/// 大库的复制与校验要几分钟，远超平台客户端默认的 30 秒。
const TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// 数据库被占用时最多等多久。
const PATIENCE: Duration = Duration::from_secs(30);
const RETRY: Duration = Duration::from_millis(250);

#[derive(Debug)]
pub struct Admin {
    client: Option<InternalClient>,
}

/// `admin.restore` 的结果里本模块要用的部分。
#[derive(Debug, Deserialize)]
pub struct Restored {
    /// 恢复后找不到影片的记录数；旧版 storaged 不统计。
    #[serde(default)]
    pub orphan_count: Option<u64>,
}

impl Admin {
    pub fn new(context: &ModuleContext) -> Self {
        let client = context.storaged_socket.as_ref().map(|socket| {
            InternalClient::new(socket, context.internal_token.clone())
                .with_identity(context.identity())
                .with_timeout(TIMEOUT)
        });
        Self { client }
    }

    /// 把数据库的一致快照写到 `dest`，它必须在 `data/backups/` 里。
    pub async fn snapshot(&self, dest: &Path) -> Result<SnapshotReport, Refusal> {
        let args = json!({ "dest": dest, "overwrite": false });
        self.command("admin.snapshot", args)
            .await
            .map_err(|error| match error {
                Failed::Unreachable | Failed::Interrupted => storage_unavailable(),
                Failed::Refused(code) if is_busy(&code) => busy(),
                Failed::Refused(_) => Refusal::new(500, "备份数据库失败，请查看日志"),
            })
    }

    /// 校验 `src` 并用它换下正式库。`src` 不会被修改，没通过校验时正式库也不变。
    pub async fn restore(&self, src: &Path) -> Result<Restored, Refusal> {
        let args = json!({ "src": src, "verify": true, "keep_backup": true });
        self.command("admin.restore", args)
            .await
            .map_err(|error| match error {
                Failed::Unreachable => storage_unavailable(),
                Failed::Interrupted => Refusal::new(
                    503,
                    "存储服务中断，无法确认恢复是否完成，请刷新页面核对数据",
                ),
                Failed::Refused(code) if is_busy(&code) => busy(),
                Failed::Refused(code) => match code.as_str() {
                    "restore_rejected" | "invalid_arguments" | "path_not_allowed" => {
                        Refusal::new(400, "备份文件已损坏或不是 MediaTree 的数据库，原数据未改动")
                    }
                    _ => Refusal::new(500, "恢复失败，原数据已保留，请查看日志"),
                },
            })
    }

    async fn command<T: DeserializeOwned>(&self, name: &str, args: Value) -> Result<T, Failed> {
        #[derive(Deserialize)]
        struct Answer<T> {
            result: T,
        }
        let client = self.client.as_ref().ok_or(Failed::Unreachable)?;
        let path = format!("{CMD_PREFIX}{name}");
        let request = CmdRequest::unfenced(args);
        let deadline = Instant::now() + PATIENCE;
        loop {
            match post::<Answer<T>>(client, &path, &request).await {
                Err(Failed::Refused(code)) if is_busy(&code) && Instant::now() < deadline => {
                    tokio::time::sleep(RETRY).await;
                }
                answer => return answer.map(|answer| answer.result),
            }
        }
    }
}

#[derive(Debug)]
enum Failed {
    /// 命令没有送达。
    Unreachable,
    /// 命令已送达，但没等到结果。
    Interrupted,
    /// storaged 给出的错误码。
    Refused(String),
}

async fn post<T: DeserializeOwned>(
    client: &InternalClient,
    path: &str,
    body: &impl Serialize,
) -> Result<T, Failed> {
    client
        .json(Method::POST, path, Some(body))
        .await
        .map_err(|error| {
            tracing::warn!(%error, path, "storaged did not complete a command");
            match error {
                ClientError::Status {
                    status: 503, code, ..
                } if code.is_empty() => Failed::Unreachable,
                ClientError::Status { code, .. } => Failed::Refused(code),
                ClientError::Connect { .. } | ClientError::NoHostSocket => Failed::Unreachable,
                _ => Failed::Interrupted,
            }
        })
}

fn is_busy(code: &str) -> bool {
    matches!(code, "busy" | "maintenance_in_progress")
}

fn busy() -> Refusal {
    Refusal::new(503, "数据库正忙，请稍后再试")
}

fn storage_unavailable() -> Refusal {
    Refusal::new(503, "存储服务暂不可用")
}
