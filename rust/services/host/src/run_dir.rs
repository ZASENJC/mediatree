//! The directory that holds the Unix sockets.

use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// Used unless `MT_RUN_ROOT` names another one.
pub const DEFAULT: &str = "/run/mediatree";
/// Leaves room for `/<module>/<generation>.sock` within the 107 bytes of a socket path.
const MAX_LENGTH: usize = 60;

/// The chosen directory. A temporary one is deleted with this value.
#[derive(Debug)]
pub struct RunDir {
    path: PathBuf,
    temporary: bool,
}

impl RunDir {
    /// Where it is.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for RunDir {
    fn drop(&mut self) {
        if self.temporary {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

/// Finds a directory the host can create private directories in, and clears sockets a
/// previous run left there.
///
/// `configured` is taken as it is. Otherwise [`DEFAULT`] is preferred, and a private
/// directory below one of `temporary` stands in where it does not exist.
///
/// # Errors
///
/// An operator-facing reason, for example a directory that belongs to somebody else.
pub fn prepare(configured: Option<&Path>, temporary: &[PathBuf]) -> Result<RunDir, String> {
    let preferred = configured.unwrap_or(Path::new(DEFAULT));
    match usable(preferred) {
        Ok(()) => {
            return Ok(RunDir {
                path: preferred.to_path_buf(),
                temporary: false,
            })
        }
        Err(Refusal::Foreign(reason)) => return Err(reason),
        Err(Refusal::NotWritable(reason)) if configured.is_some() => return Err(reason),
        Err(Refusal::NotWritable(_)) => {}
    }
    let name = format!("mediatree-{}-{}", uid(), std::process::id());
    let mut last = "没有可用的临时目录".to_string();
    for parent in temporary {
        let fallback = parent.join(&name);
        if fallback.as_os_str().len() > MAX_LENGTH {
            last = format!("{} 太长", fallback.display());
            continue;
        }
        match private(&fallback).and_then(|()| usable(&fallback).map_err(Refusal::into_reason)) {
            Ok(()) => {
                return Ok(RunDir {
                    path: fallback,
                    temporary: true,
                })
            }
            Err(reason) => last = reason,
        }
    }
    Err(format!("无法准备套接字目录：{last}"))
}

/// Creates `path` as mode 0700, or checks that an existing one is private to this user.
///
/// # Errors
///
/// An operator-facing reason.
pub fn private(path: &Path) -> Result<(), String> {
    private_or_refusal(path).map_err(Refusal::into_reason)
}

enum Refusal {
    /// Cannot be created or written; another place may do.
    NotWritable(String),
    /// Exists, but belongs to another user or is not a directory.
    Foreign(String),
}

impl Refusal {
    fn into_reason(self) -> String {
        match self {
            Refusal::NotWritable(reason) | Refusal::Foreign(reason) => reason,
        }
    }
}

fn usable(root: &Path) -> Result<(), Refusal> {
    if !root.is_dir() {
        private_or_refusal(root)?;
    }
    private_or_refusal(&root.join("host"))?;
    remove_old_sockets(root);
    Ok(())
}

fn private_or_refusal(path: &Path) -> Result<(), Refusal> {
    let failed = |error: std::io::Error| {
        Refusal::NotWritable(format!("无法创建目录 {}：{error}", path.display()))
    };
    match std::fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => return Ok(()),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(failed(error)),
    }
    // Not following links: whoever may write to the parent could plant one.
    let found = std::fs::symlink_metadata(path).map_err(failed)?;
    if !found.is_dir() || found.uid() != uid() {
        return Err(Refusal::Foreign(format!(
            "{} 已存在，但它不是当前用户（uid {}）的目录（属主 uid {}）。\
             请删除它后重启；容器里可以直接重建容器。",
            path.display(),
            uid(),
            found.uid()
        )));
    }
    if found.mode() & 0o777 != 0o700 {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).map_err(failed)?;
    }
    Ok(())
}

fn remove_old_sockets(root: &Path) {
    let entries = |path: &Path| std::fs::read_dir(path).into_iter().flatten().flatten();
    for module in entries(root).filter(|entry| entry.metadata().is_ok_and(|m| m.uid() == uid())) {
        for socket in entries(&module.path()) {
            if socket.path().extension().is_some_and(|ext| ext == "sock") {
                let _ = std::fs::remove_file(socket.path());
            }
        }
    }
}

fn uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).expect("stat").mode() & 0o777
    }

    #[test]
    fn subdirectories_are_private_and_old_sockets_go() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("run");
        let prepared = prepare(Some(&root), &[]).expect("created");
        assert_eq!(prepared.path(), root);
        drop(prepared);
        assert_eq!((mode(&root), mode(&root.join("host"))), (0o700, 0o700));

        let old = root.join("catalog");
        std::fs::create_dir(&old).expect("mkdir");
        std::fs::write(old.join("3.sock"), "").expect("write");
        prepare(Some(&root), &[]).expect("again");
        assert!(!old.join("3.sock").exists());
        private(&old).expect("tightened");
        assert_eq!(mode(&old), 0o700);
    }

    #[test]
    fn something_else_under_the_same_name_is_an_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).expect("mkdir");
        std::os::unix::fs::symlink(&elsewhere, dir.path().join("host")).expect("symlink");
        let error = prepare(Some(dir.path()), &[]).expect_err("a link is refused");
        assert!(error.contains("已存在"), "{error}");
    }

    /// Relies on `/run` not being writable for the user running the tests.
    #[test]
    fn a_temporary_directory_stands_in_when_the_default_is_missing() {
        if Path::new(DEFAULT).exists() || uid() == 0 {
            return;
        }
        let dir = tempfile::tempdir_in("/tmp").expect("tempdir");
        let long = dir.path().join("x".repeat(80));
        std::fs::create_dir(&long).expect("mkdir");
        let short = dir.path().to_path_buf();
        let chosen = prepare(None, &[long, short.clone()]).expect("fallback");
        let path = chosen.path().to_path_buf();
        assert!(path.starts_with(&short), "{}", path.display());
        assert_eq!(mode(&path), 0o700);
        drop(chosen);
        assert!(!path.exists());
    }
}
