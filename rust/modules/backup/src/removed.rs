//! `data/removed/`：storaged 为扫描清理掉的影片留的存档（DIFF-121）。
//!
//! 完整备份带上它；恢复时整个换掉，原来的留一份在 `removed.pre-restore/`。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use mt_store::removed::{batches, library_folders, FOLDER};

use crate::staging::Staging;

const REPLACED: &str = "removed.pre-restore";

/// `data` 下的存档文件，路径相对 `data`。storaged 写到一半的临时文件不算。
pub fn files(data: &Path) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for library in library_folders(data)? {
        for batch in batches(&library)? {
            files.extend(batch.path.strip_prefix(data).map(Path::to_owned));
        }
    }
    Ok(files)
}

/// 把存档复制到 `target`，已经复制过的不再复制。
pub fn copy(data: &Path, target: &Path) -> io::Result<()> {
    if data.join(FOLDER).is_dir() {
        fs::create_dir_all(target.join(FOLDER))?;
    }
    for file in files(data)? {
        let (source, copy) = (data.join(&file), target.join(&file));
        if copy.try_exists()? {
            continue;
        }
        fs::create_dir_all(copy.parent().unwrap_or(target))?;
        match fs::copy(source, copy) {
            // 正好过期，或者里面的影片刚恢复。
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            copied => _ = copied?,
        }
    }
    Ok(())
}

/// 恢复成功后留下换下的存档，只留最近一份。
pub fn keep_replaced(staging: &Staging, data: &Path) -> io::Result<()> {
    if files(&staging.replaced())?.is_empty() {
        return Ok(());
    }
    let replaced = staging.replaced().join(FOLDER);
    let kept = data.join(REPLACED);
    match fs::remove_dir_all(&kept) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => fs::rename(replaced, kept),
    }
}
