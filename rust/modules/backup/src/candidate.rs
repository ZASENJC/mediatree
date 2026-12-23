//! 换入之前的准备：解包、检查，并把封面先换进去。

use std::fs::{self, File};
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};

use mt_fs::{ArchiveError, Limits, Root};
use mt_store::removed::FOLDER;

use crate::archive::Swaps;
use crate::module::Paths;
use crate::refusal::Refusal;
use crate::restore::Source;
use crate::staging::{Journal, Kept, Staging};
use crate::{admin, artwork, space};

const CORRUPT: &str = "备份文件已损坏或不是 MediaTree 的备份，原数据未改动";
const UNMERGED: &str = "备份里的数据库带有未合并的日志文件（-wal 或 -journal），\
    单独恢复会丢失最近的修改。请在原来的 MediaTree 里重新备份一次再恢复，原数据未改动";

/// 只差换库的恢复。
#[derive(Debug)]
pub struct Prepared {
    /// 归档里只有封面时没有数据库。
    pub database: Option<PathBuf>,
    pub staging: Staging,
}

/// 失败时封面已经还原，数据库没有动过。
pub fn prepare(
    source: Source,
    staging: Option<Staging>,
    paths: &Paths,
    limits: Limits,
    swaps: &Swaps,
) -> Result<Prepared, Refusal> {
    let failed = |error| Refusal::io("恢复", &error);
    let mut staging = match staging {
        Some(staging) => staging,
        None => Staging::create(&paths.data).map_err(failed)?,
    };
    let database = match source {
        Source::Database(path) => {
            check(&path)?;
            Some(path)
        }
        Source::Archive(path) => {
            unpack(&path, &staging.contents(), paths, limits)?;
            inspect(&staging.contents())?
        }
    };
    if let Some(database) = &database {
        // storaged 要放下候选库的副本、换下来的旧库，以及换入时的日志。
        let size = fs::metadata(database).map_err(failed)?.len();
        space::ensure(&paths.data, 2 * size + paths.database_bytes(), "恢复")?;
    }
    let added = artwork::added(&staging, &paths.data).map_err(failed)?;
    let journal = Journal::Applying {
        before: Kept::look(&paths.database).map_err(failed)?,
        added: added.clone(),
    };
    staging.write(&journal).map_err(failed)?;
    swaps.begin();
    if let Err(error) = artwork::apply(&staging, &paths.data) {
        roll_back(staging, &added, paths);
        return Err(Refusal::io("恢复封面", &error));
    }
    Ok(Prepared { database, staging })
}

/// 还原封面并了结这次恢复。没做完时日志还在，下次启动再做。
pub fn roll_back(staging: Staging, added: &[PathBuf], paths: &Paths) {
    let undone = artwork::undo(&staging, added, &paths.data).and_then(|()| staging.discard());
    if let Err(error) = undone {
        tracing::error!(%error, "covers are put back at the next start");
    }
}

fn unpack(archive: &Path, target: &Path, paths: &Paths, limits: Limits) -> Result<(), Refusal> {
    let failed = |error| Refusal::io("恢复", &error);
    fs::create_dir_all(target).map_err(failed)?;
    let size = fs::metadata(archive).map_err(failed)?.len();
    // 封面很多的备份会超过固定的上限。图片几乎不能再压缩，所以放宽到与文件大小成比例。
    let total = limits
        .max_total_bytes
        .max(paths.database_bytes().max(size).saturating_mul(10));
    let budget = space::budget(target).map_err(failed)?;
    let limits = Limits {
        max_total_bytes: total.min(budget),
        max_member_bytes: total.min(budget),
        max_members: limits
            .max_members
            .max(usize::try_from(size / 1024).unwrap_or(usize::MAX)),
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

/// 只留下备份会包含的内容。返回其中的数据库。
fn inspect(contents: &Path) -> Result<Option<PathBuf>, Refusal> {
    let database = contents.join("browser.db");
    let database = database.is_file().then_some(database);
    if let Some(database) = &database {
        check(database)?;
    }
    let has_database = database.is_some();
    let mut useful = has_database;
    for entry in fs::read_dir(contents).into_iter().flatten().flatten() {
        let (name, path) = (entry.file_name(), entry.path());
        // 清理存档要与数据库配套，不能单独换。
        let known = artwork::DIRECTORIES.iter().any(|known| name == *known);
        if path.is_dir() && known && (has_database || name != FOLDER) {
            useful = true;
        } else if Some(&path) != database.as_ref() {
            let removed = if path.is_dir() {
                fs::remove_dir_all(path)
            } else {
                fs::remove_file(path)
            };
            removed.map_err(|error| Refusal::io("恢复", &error))?;
        }
    }
    if !useful {
        return Err(Refusal::new(400, CORRUPT));
    }
    Ok(database)
}

/// 明显不能用的文件在动封面之前就拒绝，其余由 storaged 校验。
fn check(database: &Path) -> Result<(), Refusal> {
    for suffix in ["-wal", "-journal"] {
        let mut beside = database.as_os_str().to_owned();
        beside.push(suffix);
        if fs::metadata(beside).is_ok_and(|found| found.len() > 0) {
            return Err(Refusal::new(400, UNMERGED));
        }
    }
    let mut start = Vec::new();
    File::open(database)
        .and_then(|file| file.take(16).read_to_end(&mut start))
        .map_err(|error| Refusal::io("恢复", &error))?;
    if start != b"SQLite format 3\0" {
        return Err(Refusal::new(400, admin::REJECTED));
    }
    Ok(())
}
