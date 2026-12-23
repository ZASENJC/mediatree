//! 对 storaged 的 `admin.*` 调用，都在这个文件里。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::http::Method;
use sdk::{ClientError, InternalClient, ModuleContext};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use storage_api::{CmdRequest, SnapshotReport, CMD_PREFIX, DAMAGED_SUFFIX};
use tokio::time::Instant;

use crate::refusal::Refusal;

/// 大库的复制与校验要几分钟，远超平台客户端默认的 30 秒。
const TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// 数据库被占用时最多等多久。
const PATIENCE: Duration = Duration::from_secs(30);
const RETRY: Duration = Duration::from_millis(250);

pub const REJECTED: &str =
    "备份文件已损坏、不是 MediaTree 的数据库，或来自更新的版本，原数据未改动";

const DAMAGED: &str = "数据库已损坏，无法备份。请先用以前的备份恢复，已有的备份都还在";

/// 换下来的旧库。storaged 用一次改名写下它，那就是恢复的提交点。
/// 旧库已损坏时改为新增一个 [`damaged_databases`]，这个文件不变。
pub fn replaced_database(live: &Path) -> PathBuf {
    beside(live, ".pre-restore")
}

/// 恢复时因为已损坏而原样留底的旧库，每次一个文件夹。
pub fn damaged_databases(live: &Path) -> io::Result<Vec<PathBuf>> {
    let first = beside(live, DAMAGED_SUFFIX);
    let prefix = first.file_name().unwrap_or_default().to_string_lossy();
    let mut found = Vec::new();
    for entry in fs::read_dir(live.parent().unwrap_or(Path::new("/")))? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with(&*prefix) {
            found.push(entry.path());
        }
    }
    Ok(found)
}

/// storaged 正在恢复，或者中断后还没有重启来收尾。
pub fn restore_unfinished(live: &Path) -> bool {
    [".restore-candidate", ".restore-undo"]
        .iter()
        .any(|suffix| beside(live, suffix).try_exists().unwrap_or(true))
}

fn beside(live: &Path, suffix: &str) -> PathBuf {
    let mut name = live.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

#[derive(Debug)]
pub struct Admin {
    client: Option<InternalClient>,
}

/// `admin.restore` 的结果里本模块要用的部分。
#[derive(Debug, Default, Deserialize)]
pub struct Restored {
    /// 恢复后找不到影片的记录数；旧版 storaged 不统计。
    #[serde(default)]
    pub orphan_count: Option<u64>,
    /// 旧库已损坏时，原样留底的文件夹。
    #[serde(default)]
    pub damaged_path: Option<PathBuf>,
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
                Failed::Refused { code, .. } => match code.as_str() {
                    code if is_busy(code) => busy(),
                    "database_damaged" => Refusal::new(500, DAMAGED),
                    "disk_full" => Refusal::new(507, "磁盘空间不足，备份未完成"),
                    _ => Refusal::new(500, "备份数据库失败，请查看日志"),
                },
            })
    }

    /// 校验 `src` 并用它换下正式库。`src` 不会被修改。
    ///
    /// 出错时不一定没有换成：命令可能已经执行而回答丢了，要用 [`restore_unfinished`]
    /// 和 [`replaced_database`] 核对。
    pub async fn restore(&self, src: &Path) -> Result<Restored, Refusal> {
        let args = json!({ "src": src, "keep_backup": true });
        self.command("admin.restore", args)
            .await
            .map_err(|error| match error {
                Failed::Unreachable => storage_unavailable(),
                Failed::Interrupted => Refusal::new(503, "存储服务中断，恢复未完成，原数据未改动"),
                Failed::Refused { code, body } => match code.as_str() {
                    code if is_busy(code) => busy(),
                    "disk_full" => Refusal::new(507, explanation(&body)),
                    "restore_rejected" | "invalid_arguments" | "path_not_allowed" => {
                        Refusal::new(400, REJECTED)
                    }
                    _ => Refusal::new(500, "恢复失败，原数据未改动，请查看日志"),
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
                Err(Failed::Refused { code, .. })
                    if is_busy(&code) && Instant::now() < deadline =>
                {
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
    /// storaged 拒绝或没有做成。
    Refused { code: String, body: String },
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
                ClientError::Status { code, body, .. } => Failed::Refused { code, body },
                ClientError::Connect { .. } | ClientError::NoHostSocket => Failed::Unreachable,
                _ => Failed::Interrupted,
            }
        })
}

/// `admin.restore` 写给用户看的原因，里面有还缺多少空间。
fn explanation(body: &str) -> String {
    let error: Value = serde_json::from_str(body).unwrap_or_default();
    let message = error["message"].as_str();
    message
        .unwrap_or("磁盘空间不足，没有恢复，原数据未改动")
        .to_owned()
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
