//! 恢复时换入封面，以及换库失败后的还原。同名的覆盖，其余保留。

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use crate::staging::Staging;

pub const DIRECTORIES: [&str; 2] = ["covers", "stills"];

/// 解包出的封面中原来没有的那些，路径相对数据目录。
pub fn added(staging: &Staging, data: &Path) -> io::Result<Vec<PathBuf>> {
    let mut added = Vec::new();
    for file in files(&staging.contents())? {
        match fs::symlink_metadata(data.join(&file)) {
            Ok(found) if found.is_dir() => {
                return Err(io::Error::new(
                    io::ErrorKind::IsADirectory,
                    "a directory is in the way of a restored cover",
                ))
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => added.push(file),
            Err(error) => return Err(error),
        }
    }
    Ok(added)
}

/// 换下的封面移进暂存区，解包出的移到原位。
pub fn apply(staging: &Staging, data: &Path) -> io::Result<()> {
    for file in files(&staging.contents())? {
        let target = data.join(&file);
        match move_file(&target, &staging.replaced().join(&file)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        move_file(&staging.contents().join(&file), &target)?;
    }
    sync_filesystem(data)
}

/// 撤销 [`apply`]，不论它做到了哪一步。中断后可以重新执行。
pub fn undo(staging: &Staging, added: &[PathBuf], data: &Path) -> io::Result<()> {
    for file in added {
        // 还在暂存区里的没有换入过。
        if !staging.contents().join(file).try_exists()? {
            remove_file(&data.join(file))?;
        }
    }
    for file in files(&staging.replaced())? {
        // 先腾出空间，磁盘写满时也能还原。
        remove_file(&data.join(&file))?;
        move_file(&staging.replaced().join(&file), &data.join(&file))?;
    }
    sync_filesystem(data)
}

/// `root` 里两个封面目录下的文件，路径相对 `root`。
fn files(root: &Path) -> io::Result<Vec<PathBuf>> {
    fn walk(root: &Path, directory: &Path, found: &mut Vec<PathBuf>) -> io::Result<()> {
        let entries = match fs::read_dir(root.join(directory)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            entries => entries?,
        };
        for entry in entries {
            let entry = entry?;
            let path = directory.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                walk(root, &path, found)?;
            } else {
                found.push(path);
            }
        }
        Ok(())
    }
    let mut found = Vec::new();
    for directory in DIRECTORIES {
        walk(root, Path::new(directory), &mut found)?;
    }
    Ok(found)
}

fn move_file(source: &Path, target: &Path) -> io::Result<()> {
    let directory = target.parent().unwrap_or(Path::new("/"));
    fs::create_dir_all(directory)?;
    match fs::rename(source, target) {
        // 封面目录可能挂在另一块盘上。
        Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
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

fn remove_file(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// 换库之前封面必须已经落盘，否则断电后可能只剩新数据库。
fn sync_filesystem(data: &Path) -> io::Result<()> {
    for directory in DIRECTORIES {
        match File::open(data.join(directory)) {
            #[cfg(target_os = "linux")]
            Ok(directory) => rustix::fs::syncfs(&directory)?,
            #[cfg(not(target_os = "linux"))]
            Ok(_) => rustix::fs::sync(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}
