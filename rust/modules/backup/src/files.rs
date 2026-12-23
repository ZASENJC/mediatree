//! 服务器上 `data/backups/` 里的备份。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use axum::extract::{Path as UrlPath, State};
use axum::response::Response;
use sdk::web::{self, blocking, Failure};
use sdk::{NewTask, Started};
use serde::Serialize;
use serde_json::json;

use crate::refusal::Refusal;
use crate::restore::{succeeded, Source};
use crate::Backup;

/// 自动备份的文件名前缀。只有它们会被自动清理。
pub const AUTOMATIC: &str = "mediatree_auto";
pub const MANUAL: &str = "mediatree_backup";

/// 任务类型。任务的 `trigger` 为 `schedule` 时是自动备份，否则是手动的。
pub const TASK: &str = "backup";
const SCOPE: &str = "server";

/// 随备份列表给界面显示。
const NOTE: &str =
    "备份包含影片库、观看记录、收藏与标签，完整备份另含封面、剧照和最近清理掉的影片记录。\
    备份不含设置（包括登录账号）和上传的字幕字体，换机器时请另行保存。";

#[derive(Debug, Serialize)]
pub struct BackupFile {
    pub name: String,
    size: u64,
    /// 毫秒时间戳。
    created_at: u64,
}

pub async fn list(State(module): State<Arc<Backup>>) -> Result<Response, Failure> {
    let backups = module.paths.backups();
    let files = blocking(move || saved(&backups))
        .await
        .map_err(|error| Refusal::io("读取备份列表", &error))?;
    Ok(web::json(&json!({ "backups": files, "note": NOTE })))
}

/// 立即备份一次，返回任务。已有备份在进行时返回那个任务。
pub async fn create(State(module): State<Arc<Backup>>) -> Result<Response, Failure> {
    let id = module.start_backup("manual").await?;
    Ok(web::json(&module.platform.tasks().get(&id).await?))
}

pub async fn delete(
    State(module): State<Arc<Backup>>,
    UrlPath(name): UrlPath<String>,
) -> Result<Response, Failure> {
    let path = module.saved_file(&name)?;
    blocking(move || fs::remove_file(path))
        .await
        .map_err(|error| Refusal::io("删除备份", &error))?;
    Ok(web::json(&json!({ "ok": true })))
}

pub async fn restore(
    State(module): State<Arc<Backup>>,
    UrlPath(name): UrlPath<String>,
) -> Result<Response, Failure> {
    let path = module.saved_file(&name)?;
    let source = if name.ends_with(".db") {
        Source::Database(path)
    } else {
        Source::Archive(path)
    };
    let restored = module.restore(source, None).await?;
    Ok(succeeded("Backup restored successfully", restored).await)
}

impl Backup {
    /// 开始一次备份，返回任务 id。
    pub(crate) async fn start_backup(
        self: &Arc<Self>,
        trigger: &str,
    ) -> Result<String, sdk::ClientError> {
        let new = NewTask::new(TASK, SCOPE, trigger);
        Ok(match self.platform.tasks().start(new).await? {
            Started::Existing(task) => task.id,
            Started::Created(task) => {
                let id = task.id().to_owned();
                tokio::spawn(Arc::clone(self).run_backup(task, trigger == "schedule"));
                id
            }
        })
    }

    fn saved_file(&self, name: &str) -> Result<PathBuf, Refusal> {
        let missing = || Refusal::new(404, "备份不存在");
        if !is_backup_name(name) {
            return Err(missing());
        }
        let path = self.paths.backups().join(name);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => Ok(path),
            _ => Err(missing()),
        }
    }
}

fn is_backup_name(name: &str) -> bool {
    let plain = !name.starts_with('.') && !name.contains(['/', '\\', '\0']);
    plain && (name.ends_with(".db") || name.ends_with(".tar.gz"))
}

/// 目录里的备份，新的在前。
fn saved(backups: &Path) -> io::Result<Vec<BackupFile>> {
    let entries = match fs::read_dir(backups) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries?,
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        // 列目录期间被删掉的文件读不到信息，跳过即可。
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if metadata.is_file() && is_backup_name(&name) {
            files.push(BackupFile {
                name,
                size: metadata.len(),
                created_at: metadata.modified().map_or(0, milliseconds),
            });
        }
    }
    files.sort_by(|a, b| (b.created_at, &b.name).cmp(&(a.created_at, &a.name)));
    Ok(files)
}

pub fn milliseconds(time: SystemTime) -> u64 {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

/// 自动备份只留最新的 `keep` 份，手动备份不动。
pub fn prune(backups: &Path, keep: usize) -> io::Result<()> {
    let automatic = saved(backups)?
        .into_iter()
        .filter(|file| is_automatic(&file.name));
    for file in automatic.skip(keep) {
        fs::remove_file(backups.join(&file.name))?;
        tracing::info!(name = %file.name, "removed an old automatic backup");
    }
    Ok(())
}

/// `mediatree_auto_20261222_040000.db`，或带序号的 `…_1.db`。
fn is_automatic(name: &str) -> bool {
    name.strip_prefix(AUTOMATIC)
        .and_then(|rest| rest.strip_suffix(".db"))
        .is_some_and(|rest| {
            rest.starts_with('_')
                && rest
                    .bytes()
                    .all(|byte| byte == b'_' || byte.is_ascii_digit())
        })
}
