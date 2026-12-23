//! The directory that holds the Unix sockets.

use std::fs::File;
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use rustix::fs::{Mode, OFlags};

/// Used unless `MT_RUN_ROOT` names another one.
pub const DEFAULT: &str = "/run/mediatree";
/// Leaves room for `/<module>/<generation>.sock` within the 103 bytes of a socket path.
const MAX_LENGTH: usize = 60;
/// How many names to try in a directory that others can write to as well.
const NAMES: u32 = 100;

/// The chosen directory. One made inside a shared directory is deleted with this value.
#[derive(Debug)]
pub struct RunDir {
    path: PathBuf,
    /// Keeps a second host of the same user away from a directory made in a shared one.
    lock: Option<File>,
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
        if self.lock.is_some() {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

/// The directories that others can write to as well, for [`prepare`]. A container always has
/// the last one, even with a read-only file system.
#[must_use]
pub fn shared() -> [PathBuf; 3] {
    [std::env::temp_dir(), "/tmp".into(), "/dev/shm".into()]
}

/// Finds a directory in which every module can open its socket, and clears those a previous
/// run left there.
///
/// `configured`, or else [`DEFAULT`], is used as it is when it is private to this user or
/// can be created. In the image it is open to everybody, because the container may run as
/// any user. A private directory is then made inside it or, unless `configured` rules that
/// out, inside one of `shared`.
///
/// # Errors
///
/// An operator-facing reason.
pub fn prepare(configured: Option<&Path>, shared: &[PathBuf]) -> Result<RunDir, String> {
    let preferred = configured.unwrap_or(Path::new(DEFAULT));
    if let Ok(dir) = whole(preferred) {
        return Ok(dir);
    }
    let shared = shared.iter().filter(|_| configured.is_none());
    let mut reason = String::new();
    for parent in std::iter::once(preferred).chain(shared.map(PathBuf::as_path)) {
        match within(parent) {
            Ok(dir) => return Ok(dir),
            Err(error) => reason = error,
        }
    }
    Err(format!("无法准备套接字目录：{reason}"))
}

/// The directories [`prepare`] may have chosen for a host of this user that runs now.
#[must_use]
pub fn candidates(configured: Option<&Path>, shared: &[PathBuf]) -> Vec<PathBuf> {
    let preferred = configured.unwrap_or(Path::new(DEFAULT));
    let parents = std::iter::once(preferred).chain(shared.iter().map(PathBuf::as_path));
    let within = parents.flat_map(|parent| (1..=NAMES).map(|number| name(parent, number)));
    std::iter::once(preferred.to_path_buf())
        .chain(within)
        .filter(|path| std::fs::symlink_metadata(path).is_ok_and(|found| is_private(&found)))
        .collect()
}

/// Creates `path` as mode 0700, or checks that an existing one belongs to this user.
///
/// # Errors
///
/// An operator-facing reason.
pub fn private(path: &Path) -> Result<(), String> {
    create(path)?;
    // Not following links: whoever may write to the parent could plant one.
    let found = std::fs::symlink_metadata(path).map_err(|error| cannot_create(path, &error))?;
    if !found.is_dir() || found.uid() != uid() {
        return Err(format!(
            "{} 已存在，但它不是当前用户（uid {}）的目录（属主 uid {}）",
            path.display(),
            uid(),
            found.uid()
        ));
    }
    if found.mode() & 0o7777 != 0o700 {
        make_private(path)?;
    }
    Ok(())
}

fn whole(path: &Path) -> Result<RunDir, String> {
    create(path)?;
    let found = std::fs::symlink_metadata(path).map_err(|error| cannot_create(path, &error))?;
    if !is_private(&found) {
        return Err(format!("{} 不是当前用户私有的目录", path.display()));
    }
    checked(RunDir {
        path: path.to_path_buf(),
        lock: None,
    })
}

fn within(parent: &Path) -> Result<RunDir, String> {
    for number in 1..=NAMES {
        let path = name(parent, number);
        create(&path)?;
        if let Some(lock) = claim(&path) {
            let lock = Some(lock);
            return checked(RunDir { path, lock });
        }
    }
    Err(format!("{} 里的名字都被占用了", parent.display()))
}

fn name(parent: &Path, number: u32) -> PathBuf {
    parent.join(match number {
        1 => format!("mt-{}", uid()),
        _ => format!("mt-{}-{number}", uid()),
    })
}

/// Locks `path`, unless it is somebody else's, open to others or in use.
fn claim(path: &Path) -> Option<File> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let dir = File::from(rustix::fs::open(path, flags, Mode::empty()).ok()?);
    dir.try_lock().ok()?;
    // Its last user may have deleted it a moment ago.
    let (locked, found) = (dir.metadata().ok()?, std::fs::symlink_metadata(path).ok()?);
    let same = (locked.dev(), locked.ino()) == (found.dev(), found.ino());
    (same && is_private(&locked)).then_some(dir)
}

/// Opens a socket the way the modules do. They refuse a place that others could tamper
/// with, and some file systems hold no sockets at all.
fn checked(dir: RunDir) -> Result<RunDir, String> {
    let path = dir.path();
    let unusable = |reason: &str| format!("{} 不能放套接字：{reason}", path.display());
    if path.as_os_str().len() > MAX_LENGTH {
        return Err(unusable("路径太长"));
    }
    private(&path.join("host"))?;
    remove_old_sockets(path);
    let probe = path.join("host/probe.sock");
    let opened = mt_ipc::Endpoint::new(&probe).and_then(|probe| mt_ipc::bind(&probe, false));
    let _ = std::fs::remove_file(&probe);
    opened.map_err(|error| unusable(&error.to_string()))?;
    Ok(dir)
}

fn create(path: &Path) -> Result<(), String> {
    match std::fs::DirBuilder::new().mode(0o700).create(path) {
        // The parent can add a set-group-ID bit.
        Ok(()) => make_private(path),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(cannot_create(path, &error)),
    }
}

fn make_private(path: &Path) -> Result<(), String> {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
        .map_err(|error| cannot_create(path, &error))
}

fn cannot_create(path: &Path, error: &std::io::Error) -> String {
    format!("无法创建目录 {}：{error}", path.display())
}

fn is_private(found: &std::fs::Metadata) -> bool {
    found.is_dir() && found.uid() == uid() && found.mode() & 0o7777 == 0o700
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
        std::fs::metadata(path).expect("stat").mode() & 0o7777
    }

    fn directory(mode: u32) -> tempfile::TempDir {
        let dir = tempfile::tempdir_in("/tmp").expect("tempdir");
        let mode = std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(dir.path(), mode).expect("chmod");
        dir
    }

    /// A directory like `/tmp`, except that it belongs to this user.
    fn shared() -> tempfile::TempDir {
        directory(0o1777)
    }

    #[test]
    fn a_private_directory_is_used_as_it_is() {
        let dir = directory(0o700);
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
    fn hosts_that_share_a_directory_get_one_of_their_own() {
        let dir = shared();
        let first = prepare(Some(dir.path()), &[]).expect("first");
        let second = prepare(Some(dir.path()), &[]).expect("second");
        assert_ne!(first.path(), second.path());
        for host in [&first, &second] {
            assert_eq!(host.path().parent(), Some(dir.path()));
            assert_eq!(mode(host.path()), 0o700);
        }
        assert_eq!(mode(dir.path()), 0o1777);
        let found = candidates(Some(dir.path()), &[]);
        assert_eq!(found, [first.path(), second.path()]);
        let path = first.path().to_path_buf();
        drop(first);
        assert!(!path.exists());

        // Left by a host that was killed.
        std::fs::create_dir_all(path.join("catalog")).expect("mkdir");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        std::fs::write(path.join("catalog/3.sock"), "").expect("write");
        let again = prepare(Some(dir.path()), &[]).expect("again");
        assert_eq!(again.path(), path);
        assert!(!path.join("catalog/3.sock").exists());
    }

    #[test]
    fn names_taken_by_something_else_are_passed_over() {
        let dir = shared();
        let elsewhere = tempfile::tempdir_in("/tmp").expect("tempdir");
        let name = |suffix: &str| dir.path().join(format!("mt-{}{suffix}", uid()));
        std::os::unix::fs::symlink(elsewhere.path(), name("")).expect("symlink");
        std::fs::write(name("-2"), "").expect("write");
        std::fs::create_dir(name("-3")).expect("mkdir");
        let open = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(name("-3"), open).expect("chmod");
        let prepared = prepare(Some(dir.path()), &[]).expect("prepared");
        assert_eq!(prepared.path(), name("-4"));
        assert_eq!(candidates(Some(dir.path()), &[]), [prepared.path()]);
        let mut planted = std::fs::read_dir(elsewhere.path()).expect("read");
        assert!(planted.next().is_none());
    }

    #[test]
    fn a_place_where_modules_could_not_open_their_sockets_is_refused() {
        let dir = directory(0o777);
        let long = dir.path().join("x".repeat(80));
        let error = prepare(Some(&long), &[]).expect_err("too long");
        assert!(error.contains("路径太长"), "{error}");

        // Whoever may write to it without a sticky bit could replace what is inside.
        let error = prepare(Some(dir.path()), &[]).expect_err("open");
        assert!(error.contains("不能放套接字"), "{error}");
        assert!(!dir.path().join(format!("mt-{}", uid())).exists());
    }

    /// Relies on `/run` not being writable for the user running the tests.
    #[test]
    fn a_shared_directory_stands_in_when_the_default_is_missing() {
        if Path::new(DEFAULT).exists() || uid() == 0 {
            return;
        }
        let dir = shared();
        let long = dir.path().join("x".repeat(80));
        std::fs::create_dir(&long).expect("mkdir");
        let chosen = prepare(None, &[long, dir.path().to_path_buf()]).expect("fallback");
        assert_eq!(chosen.path().parent(), Some(dir.path()));
    }
}
