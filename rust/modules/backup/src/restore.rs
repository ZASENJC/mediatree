//! 恢复：校验全部通过后才换库，换库之后才动封面。

use std::fs::{self, File};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use axum::extract::State;
use axum::response::Response;
use mt_fs::{ArchiveError, Limits, Root};
use sdk::web::{self, blocking, Failure, JsonObject};
use serde_json::json;

use crate::module::Paths;
use crate::refusal::Refusal;
use crate::staging::{self, Staging};
use crate::{space, Backup};

const CORRUPT: &str = "备份文件已损坏或不是 MediaTree 的备份，原数据未改动";
const ARTWORK: [&str; 2] = ["covers", "stills"];

/// 要恢复的文件，已确认在数据目录里。
#[derive(Debug)]
pub enum Source {
    Database(PathBuf),
    Archive(PathBuf),
}

/// `POST /api/restore`：恢复数据目录里已有的文件。
pub async fn from_path(
    State(module): State<Arc<Backup>>,
    body: JsonObject,
) -> Result<Response, Failure> {
    let requested = requested_path(&body)?;
    let data = module.paths.data.clone();
    let source = blocking(move || locate(&requested, &data)).await?;
    let message = match source {
        Source::Database(_) => "Database restored successfully",
        Source::Archive(_) => "Full backup restored successfully",
    };
    let orphans = module.restore(source, None).await?;
    Ok(succeeded(message, orphans))
}

/// 恢复成功的响应。`orphan_count` 缺失表示没有统计。
pub fn succeeded(message: &str, orphans: Option<u64>) -> Response {
    let mut body = json!({ "ok": true, "message": message });
    if let Some(orphans) = orphans {
        body["orphan_count"] = json!(orphans);
    }
    web::json(&body)
}

fn requested_path(body: &JsonObject) -> Result<String, Failure> {
    use serde_json::Value;
    match body.get("path").map(web::to_json).unwrap_or_default() {
        Value::String(path) if !path.is_empty() => Ok(path),
        Value::Null | Value::String(_) => Err(Failure::text(400, "Backup file path required")),
        _ => Err(Failure::text(400, "Invalid backup file path")),
    }
}

/// Python 的 `_validate_backup_path`：先看后缀，再看真实位置，最后看是否存在。
fn locate(requested: &str, data: &Path) -> Result<Source, Refusal> {
    let refuse = |message: &str| Refusal::new(400, message);
    let path = Path::new(requested);
    let suffix = path.extension().map_or_else(String::new, |suffix| {
        format!(".{}", suffix.to_string_lossy())
    });
    let archive = match suffix.to_lowercase().as_str() {
        ".db" => false,
        ".gz" => true,
        _ => {
            return Err(Refusal::new(
                400,
                format!("Invalid backup file type: {suffix}"),
            ))
        }
    };
    let invalid = |_| refuse("Invalid backup file path");
    let resolved = resolve(path).map_err(invalid)?;
    let data = fs::canonicalize(data).map_err(invalid)?;
    if !resolved.starts_with(data) {
        return Err(refuse("Backup file path is outside data directory"));
    }
    match fs::metadata(&resolved) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Err(refuse("Invalid backup file")),
        Err(_) => return Err(refuse("Backup file not found")),
    }
    Ok(if archive {
        Source::Archive(resolved)
    } else {
        Source::Database(resolved)
    })
}

/// 等同于 Python 的 `Path.resolve()`：跟随链接，末尾若干级可以不存在。
fn resolve(path: &Path) -> io::Result<PathBuf> {
    let mut resolved = PathBuf::new();
    for component in std::path::absolute(path)?.components() {
        match component {
            Component::ParentDir => {
                resolved.pop();
            }
            component => {
                resolved.push(component);
                match fs::canonicalize(&resolved) {
                    Ok(real) => resolved = real,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
            }
        }
    }
    Ok(resolved)
}

/// 已校验、等待换入的内容。
struct Candidate {
    database: Option<PathBuf>,
    artwork: Vec<&'static str>,
}

impl Backup {
    /// 恢复 `source`，返回孤立记录数。`staging` 是它所在的暂存区，恢复结束后删除。
    ///
    /// 在独立任务里执行：客户端断开时也会做完，不会停在换了库却没归位封面的中间状态。
    pub(crate) async fn restore(
        self: &Arc<Self>,
        source: Source,
        staging: Option<Staging>,
    ) -> Result<Option<u64>, Refusal> {
        let module = Arc::clone(self);
        let work = tokio::spawn(async move {
            let _turn = module.turn.lock().await;
            module.restore_now(source, staging).await
        });
        work.await.unwrap_or_else(|error| {
            tracing::error!(%error, "a restore stopped unexpectedly");
            Err(Refusal::new(500, "恢复失败，请查看日志"))
        })
    }

    async fn restore_now(
        &self,
        source: Source,
        staging: Option<Staging>,
    ) -> Result<Option<u64>, Refusal> {
        let (paths, limits) = (self.paths.clone(), self.limits);
        let (candidate, staging) =
            blocking(move || prepare(source, staging, &paths, limits)).await?;
        let mut orphans = None;
        if let Some(database) = &candidate.database {
            orphans = self.admin.restore(database).await?.orphan_count;
            tracing::info!(?orphans, "the database was restored");
        }
        if let Some(staging) = staging.filter(|_| !candidate.artwork.is_empty()) {
            let data = self.paths.data.clone();
            let replaced = candidate.database.is_some();
            blocking(move || {
                staging
                    .commit()
                    .and_then(|()| move_artwork(&staging.contents(), &data))
                    .map_err(|error| artwork_failed(&error, replaced))
            })
            .await?;
        }
        Ok(orphans)
    }
}

fn artwork_failed(error: &io::Error, database_replaced: bool) -> Refusal {
    let refusal = Refusal::io("恢复封面", error);
    if database_replaced {
        Refusal::new(500, format!("数据库已恢复，但{refusal}"))
    } else {
        refusal
    }
}

fn prepare(
    source: Source,
    staging: Option<Staging>,
    paths: &Paths,
    limits: Limits,
) -> Result<(Candidate, Option<Staging>), Refusal> {
    let failed = |error| Refusal::io("恢复", &error);
    let (candidate, staging) = match source {
        Source::Database(path) => {
            let candidate = Candidate {
                database: Some(path),
                artwork: Vec::new(),
            };
            (candidate, staging)
        }
        Source::Archive(path) => {
            let staging = match staging {
                Some(staging) => staging,
                None => Staging::create(&paths.data).map_err(failed)?,
            };
            unpack(&path, &staging.contents(), paths, limits)?;
            (inspect(&staging.contents())?, Some(staging))
        }
    };
    if let Some(database) = &candidate.database {
        // storaged 会复制一份候选库来校验，并保留换下来的旧库。
        let size = fs::metadata(database).map_err(failed)?.len();
        space::ensure(&paths.data, size + paths.database_bytes(), "恢复")?;
    }
    Ok((candidate, staging))
}

fn unpack(archive: &Path, target: &Path, paths: &Paths, limits: Limits) -> Result<(), Refusal> {
    let failed = |error| Refusal::io("恢复", &error);
    fs::create_dir_all(target).map_err(failed)?;
    let total = limits.max_total_bytes.max(paths.database_bytes() * 10);
    let budget = space::budget(target).map_err(failed)?;
    let limits = Limits {
        max_total_bytes: total.min(budget),
        max_member_bytes: total.min(budget),
        ..limits
    };
    let root = Root::new(target).map_err(|_| Refusal::new(500, "恢复失败，请查看日志"))?;
    let report = mt_fs::extract_file(archive, &root, limits).map_err(|error| {
        tracing::warn!(%error, "a backup archive was refused");
        match error {
            ArchiveError::ForbiddenMemberType { .. } => {
                Refusal::new(400, "Unsupported backup member type")
            }
            ArchiveError::PathEscape { .. } | ArchiveError::SymlinkEscape { .. } => {
                Refusal::new(400, "Invalid backup archive path")
            }
            ArchiveError::TooLarge { limit, .. } if limit < total => Refusal::new(
                507,
                format!(
                    "磁盘剩余空间不足，无法解包备份：可用 {}",
                    space::megabytes(budget)
                ),
            ),
            ArchiveError::TooLarge { .. } => Refusal::new(
                400,
                format!(
                    "备份解压后超过 {} 的上限，原数据未改动",
                    space::megabytes(total)
                ),
            ),
            ArchiveError::TooManyMembers { limit } => Refusal::new(
                400,
                format!("备份里的文件超过 {limit} 个的上限，原数据未改动"),
            ),
            ArchiveError::Io(error) if error.kind() == io::ErrorKind::StorageFull => {
                Refusal::io("恢复", &error)
            }
            _ => Refusal::new(400, CORRUPT),
        }
    })?;
    tracing::info!(
        files = report.files,
        bytes = report.bytes,
        "unpacked a backup"
    );
    Ok(())
}

/// 只取备份会包含的三项，其余成员忽略。
fn inspect(contents: &Path) -> Result<Candidate, Refusal> {
    let database = contents.join("browser.db");
    let candidate = Candidate {
        database: database.is_file().then_some(database),
        artwork: ARTWORK
            .into_iter()
            .filter(|name| contents.join(name).is_dir())
            .collect(),
    };
    if candidate.database.is_none() && candidate.artwork.is_empty() {
        return Err(Refusal::new(400, CORRUPT));
    }
    Ok(candidate)
}

/// 把解包出的封面移进数据目录，同名的覆盖，其余保留。可以重复执行。
/// 个别文件失败不影响其他文件，最后返回第一个错误。
pub fn move_artwork(contents: &Path, data: &Path) -> io::Result<()> {
    let mut result = Ok(());
    for name in ARTWORK {
        let source = contents.join(name);
        if source.is_dir() {
            result = result.and(move_directory(&source, &data.join(name)));
        }
    }
    result
}

fn move_directory(source: &Path, target: &Path) -> io::Result<()> {
    fs::create_dir_all(target)?;
    let mut result = Ok(());
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let target = target.join(entry.file_name());
        let moved = if entry.file_type()?.is_dir() {
            move_directory(&entry.path(), &target)
        } else {
            move_file(&entry.path(), &target)
        };
        result = result.and(moved);
    }
    result
}

fn move_file(source: &Path, target: &Path) -> io::Result<()> {
    match fs::rename(source, target) {
        // 封面目录可能挂在另一块盘上。
        Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
            let directory = target.parent().unwrap_or(Path::new("/"));
            let mut copy = tempfile::NamedTempFile::new_in(directory)?;
            io::copy(&mut File::open(source)?, &mut copy)?;
            copy.as_file()
                .set_permissions(fs::metadata(source)?.permissions())?;
            copy.persist(target)?;
            fs::remove_file(source)
        }
        result => result,
    }
}

/// 处理上一个进程留下的暂存目录：换库之后被中断的继续归位封面，其余删除。
pub fn finish_interrupted(leftovers: &[PathBuf], data: &Path) {
    for directory in leftovers {
        if staging::is_committed(directory) {
            tracing::info!("finishing an interrupted restore");
            if let Err(error) = move_artwork(&staging::contents(directory), data) {
                tracing::error!(%error, "cannot finish an interrupted restore");
                continue;
            }
        }
        if let Err(error) = fs::remove_dir_all(directory) {
            tracing::warn!(%error, "cannot remove an unfinished restore");
        }
    }
}
