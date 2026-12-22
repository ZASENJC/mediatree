//! `data/.restore/`：上传和解包用的暂存区，每次恢复一个子目录。
//!
//! 正式库换好之后、封面归位之前进程可能被杀。[`Staging::commit`] 留下标记，
//! 下次启动凭它把剩下的封面归位；没有标记的目录直接删除。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use mt_fs::Root;

const DIRECTORY: &str = ".restore";
const COMMITTED: &str = "committed";

#[derive(Debug)]
pub struct Staging {
    directory: tempfile::TempDir,
}

impl Staging {
    pub fn create(data: &Path) -> io::Result<Self> {
        let parent = data.join(DIRECTORY);
        fs::create_dir_all(&parent)?;
        Ok(Self {
            directory: tempfile::tempdir_in(parent)?,
        })
    }

    /// 上传的文件。
    pub fn upload(&self, extension: &str) -> PathBuf {
        self.directory.path().join(format!("upload.{extension}"))
    }

    /// 解包目录。
    pub fn contents(&self) -> PathBuf {
        contents(self.directory.path())
    }

    /// 从这里起，恢复只能继续，不能放弃。
    pub fn commit(&self) -> io::Result<()> {
        let marker = Root::new(self.directory.path())
            .and_then(|root| root.resolve_for_create(COMMITTED))
            .map_err(io::Error::other)?;
        mt_fs::write_atomic(&marker, b"")
    }
}

pub fn contents(staging: &Path) -> PathBuf {
    staging.join("contents")
}

/// 上一个进程留下的暂存目录。
pub fn leftovers(data: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(data.join(DIRECTORY)) else {
        return Vec::new();
    };
    entries.flatten().map(|entry| entry.path()).collect()
}

pub fn is_committed(staging: &Path) -> bool {
    staging.join(COMMITTED).is_file()
}
