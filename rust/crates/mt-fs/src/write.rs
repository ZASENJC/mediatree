use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::OwnedFd;
use std::time::{SystemTime, UNIX_EPOCH};

use rustix::fs::{
    fchmod, openat, renameat, statat, unlinkat, AtFlags, FileType, Mode, OFlags, RawMode,
};
use rustix::io::Errno;

use crate::path::sync_directory;
use crate::Contained;

/// 原子地替换文件内容。已有文件保留权限，新文件只有所有者可读写（配置里有凭据）。
pub fn write_atomic(target: &Contained, contents: &[u8]) -> io::Result<()> {
    write_atomic_with(target, 0o600, |file| file.write_all(contents))
}

/// [`write_atomic`] 的流式版本。`mode` 只用于新文件。
pub fn write_atomic_with(
    target: &Contained,
    mode: u32,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    let (directory, name) = target.parent()?;
    let mode = match statat(directory, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) if FileType::from_raw_mode(stat.st_mode).is_file() => {
            Mode::from_raw_mode(stat.st_mode) & Mode::from_raw_mode(0o777)
        }
        _ => Mode::from_raw_mode(mode as RawMode),
    };
    replace(directory, name, mode, |file| {
        write(file)?;
        // 改名前必须落盘，否则断电后文件名可能指向空内容。
        file.sync_all()
    })?;
    sync_directory(directory).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("the file was replaced but the directory could not be synced: {error}"),
        )
    })
}

/// 写入同目录的临时文件再改名。不改动原文件的 inode，它的其他硬链接保持原样。
pub(crate) fn replace(
    directory: &OwnedFd,
    name: &OsStr,
    mode: Mode,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    let (temporary, mut file) = create_temporary(directory)?;
    let replaced = write(&mut file)
        .and_then(|()| Ok(fchmod(&file, mode)?))
        .and_then(|()| Ok(renameat(directory, &temporary, directory, name)?));
    if replaced.is_err() {
        let _ = unlinkat(directory, &temporary, AtFlags::empty());
    }
    replaced
}

fn create_temporary(directory: &OwnedFd) -> io::Result<(String, File)> {
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
    for attempt in 0..100 {
        // 不含原文件名：长标题加上后缀会超过 255 字节。
        let name = format!(".mt-{}-{:x}.tmp", std::process::id(), seed + attempt);
        match openat(directory, &name, flags, Mode::from_raw_mode(0o600)) {
            Ok(fd) => return Ok((name, fd.into())),
            Err(Errno::EXIST) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}
