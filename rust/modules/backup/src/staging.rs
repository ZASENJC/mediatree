//! `data/.restore/`：每次恢复一个子目录，存放上传的文件、解包内容、换下的封面和日志。

use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use mt_fs::Root;
use serde::{Deserialize, Serialize};

const DIRECTORY: &str = ".restore";
const JOURNAL: &str = "journal.json";

/// 日志存在就表示这次恢复还没收尾，进程重启后由 [`crate::swap`] 接着处理。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum Journal {
    /// 正在换入，封面可能只换了一部分。
    Applying {
        /// 换库之前的 `browser.db.pre-restore`。storaged 提交时替换这个文件，
        /// 所以它变了就说明数据库换成功了。
        previous: Option<Stamp>,
        /// 原来没有、由这次恢复新增的封面。
        added: Vec<PathBuf>,
    },
    /// 已经换好，但还没确认其他模块收到通知。
    Restored,
}

/// 用来判断一个文件有没有被替换。不用 inode，它在部分网络盘上重新挂载后会变。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    seconds: i64,
    nanoseconds: i64,
    size: u64,
}

impl Stamp {
    pub fn of(path: &Path) -> io::Result<Option<Self>> {
        match fs::symlink_metadata(path) {
            Ok(metadata) => Ok(Some(Self {
                seconds: metadata.mtime(),
                nanoseconds: metadata.mtime_nsec(),
                size: metadata.size(),
            })),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }
}

/// 一次恢复的暂存目录。丢弃时删除，写过日志的除外。
#[derive(Debug)]
pub struct Staging {
    directory: PathBuf,
    journaled: bool,
}

impl Staging {
    pub fn create(data: &Path) -> io::Result<Self> {
        let parent = data.join(DIRECTORY);
        fs::create_dir_all(&parent)?;
        Ok(Self {
            directory: tempfile::tempdir_in(parent)?.keep(),
            journaled: false,
        })
    }

    /// 上一个进程留下的，没有日志的已直接删除。
    pub fn leftovers(data: &Path) -> Vec<Self> {
        let Ok(entries) = fs::read_dir(data.join(DIRECTORY)) else {
            return Vec::new();
        };
        entries
            .flatten()
            .map(|entry| Self {
                journaled: entry.path().join(JOURNAL).exists(),
                directory: entry.path(),
            })
            .filter(|staging| staging.journaled)
            .collect()
    }

    /// 上传的文件。
    pub fn upload(&self, extension: &str) -> PathBuf {
        self.directory.join(format!("upload.{extension}"))
    }

    /// 解包目录。
    pub fn contents(&self) -> PathBuf {
        self.directory.join("contents")
    }

    /// 被这次恢复换下的封面。
    pub fn replaced(&self) -> PathBuf {
        self.directory.join("replaced")
    }

    pub fn write(&mut self, journal: &Journal) -> io::Result<()> {
        let file = Root::new(&self.directory)
            .and_then(|root| root.resolve_for_create(JOURNAL))
            .map_err(io::Error::other)?;
        mt_fs::write_atomic(&file, &serde_json::to_vec(journal)?)?;
        self.journaled = true;
        Ok(())
    }

    pub fn journal(&self) -> io::Result<Journal> {
        Ok(serde_json::from_slice(&fs::read(
            self.directory.join(JOURNAL),
        )?)?)
    }

    /// 这次恢复已经了结。日志最先删，免得删到一半被杀后重新处理。
    pub fn discard(mut self) -> io::Result<()> {
        fs::remove_file(self.directory.join(JOURNAL))?;
        self.journaled = false;
        Ok(())
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if self.journaled {
            return;
        }
        if let Err(error) = fs::remove_dir_all(&self.directory) {
            tracing::warn!(%error, "cannot remove a staging directory");
        }
    }
}
