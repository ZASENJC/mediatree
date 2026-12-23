use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use jiff::ZonedDateTime;
use rustix::io::Errno;
use sdk::web::blocking;

use crate::archive::Contents;
use crate::refusal::Refusal;
use crate::staging::Staging;
use crate::{removed, space, Backup};

/// 没做完的备份和正在下载的核心备份。启动时删除，列表里不出现。
pub const PARTIAL_PREFIX: &str = ".partial-";

/// 数据库的一致快照。丢弃时删除，除非先 [`Snapshot::publish`]。
#[derive(Debug)]
pub struct Snapshot {
    path: tempfile::TempPath,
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
                    sync_directory(&directory)?;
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

/// 部分网络盘不能同步目录，那里只能等服务器自己写回。
fn sync_directory(directory: &Path) -> io::Result<()> {
    match rustix::fs::fsync(File::open(directory)?) {
        Err(Errno::INVAL | Errno::NOTSUP | Errno::NOSYS) => Ok(()),
        synced => Ok(synced?),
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
        self.take_snapshot().await
    }

    /// 数据库快照，以及与它配套的清理存档的副本。
    ///
    /// 存档在快照前后各复制一次：中间恢复的影片只在前一次里，中间清理的只在后一次里。
    /// 两边都有的影片，恢复后由 storaged 去掉多余的。
    pub(crate) async fn full_snapshot(&self) -> Result<Contents, Refusal> {
        let _turn = self.take_turn().await?;
        let failed = |error| Refusal::io("备份", &error);
        let data = self.paths.data.clone();
        let copied = blocking(move || {
            let copies = Staging::create(&data)?;
            removed::copy(&data, &copies.contents()).map(|()| copies)
        });
        let copies = copied.await.map_err(failed)?;
        let snapshot = self.take_snapshot().await?;
        let data = self.paths.data.clone();
        let completed = blocking(move || removed::copy(&data, &copies.contents()).map(|()| copies));
        Ok(Contents {
            snapshot,
            removed: completed.await.map_err(failed)?,
            data: self.paths.data.clone(),
            unchanged: self.swaps.watch(),
        })
    }

    async fn take_snapshot(&self) -> Result<Snapshot, Refusal> {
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
        report.map(|_| Snapshot { path })
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn a_disk_that_cannot_sync_directories_is_accepted() {
        // `/proc` 和部分 SMB 共享一样，对目录 `fsync` 返回 `EINVAL`。
        let unsupported = File::open("/proc").unwrap().sync_all().unwrap_err();
        assert_eq!(
            unsupported.raw_os_error(),
            Some(Errno::INVAL.raw_os_error())
        );
        sync_directory(Path::new("/proc")).unwrap();
        assert!(sync_directory(Path::new("/missing")).is_err());
    }
}
