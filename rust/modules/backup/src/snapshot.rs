use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use jiff::ZonedDateTime;
use sdk::web::blocking;

use crate::refusal::Refusal;
use crate::{space, Backup};

/// 未完成的快照。启动时删除，列表里不出现。
pub const PARTIAL_PREFIX: &str = ".partial-";

/// 数据库的一致快照。丢弃时删除，除非先 [`Snapshot::publish`]。
#[derive(Debug)]
pub struct Snapshot {
    path: tempfile::TempPath,
    pub healthy: bool,
}

impl Snapshot {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 落盘后改名为 `<stem>_<时间>.db`，重名时追加序号。
    pub fn publish(self, stem: &str, stamp: &str) -> io::Result<PathBuf> {
        File::open(&self.path)?.sync_all()?;
        let directory = self.path.parent().unwrap_or(Path::new("")).to_owned();
        let mut source = self.path;
        for attempt in 0u32.. {
            let suffix = if attempt == 0 {
                String::new()
            } else {
                format!("_{attempt}")
            };
            let target = directory.join(format!("{stem}_{stamp}{suffix}.db"));
            match source.persist_noclobber(&target) {
                Ok(()) => {
                    File::open(&directory)?.sync_all()?;
                    return Ok(target);
                }
                Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                    source = error.path;
                }
                Err(error) => return Err(error.error),
            }
        }
        unreachable!("every name is taken")
    }
}

/// 与 Python 的 `%Y%m%d_%H%M%S` 相同，本地时间。
pub fn stamp() -> String {
    ZonedDateTime::now().strftime("%Y%m%d_%H%M%S").to_string()
}

/// 删除未完成的快照和校验时产生的 `-wal`、`-shm`，`except` 除外。
pub fn remove_partial(backups: &Path, prefix: &str, except: Option<&Path>) {
    let Ok(entries) = fs::read_dir(backups) else {
        return;
    };
    for path in entries.flatten().map(|entry| entry.path()) {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if name.starts_with(prefix) && Some(path.as_path()) != except {
            if let Err(error) = fs::remove_file(&path) {
                tracing::warn!(%error, "cannot remove an unfinished snapshot");
            }
        }
    }
}

impl Backup {
    /// 生成快照。
    pub(crate) async fn snapshot(&self) -> Result<Snapshot, Refusal> {
        let _turn = self.take_turn().await?;
        let paths = self.paths.clone();
        let path = blocking(move || {
            let backups = paths.backups();
            fs::create_dir_all(&backups).map_err(|error| Refusal::io("备份", &error))?;
            space::ensure(&backups, paths.database_bytes(), "备份")?;
            // 只借用它的随机名字：storaged 要求目标不存在。
            let name = tempfile::Builder::new()
                .prefix(PARTIAL_PREFIX)
                .suffix(".tmp")
                .tempfile_in(&backups)
                .map_err(|error| Refusal::io("备份", &error))?
                .into_temp_path();
            fs::remove_file(&name).map_err(|error| Refusal::io("备份", &error))?;
            Ok::<_, Refusal>(name)
        })
        .await?;
        let report = self.admin.snapshot(&path).await;
        let backups = self.paths.backups();
        let path = blocking(move || {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            remove_partial(&backups, &name, Some(&path));
            path
        })
        .await;
        let report = report?;
        let healthy = report.integrity_check == "ok";
        if !healthy {
            tracing::error!("the snapshot did not pass its integrity check");
        }
        Ok(Snapshot { path, healthy })
    }
}
