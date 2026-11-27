//! Binding is serialized on the private directory inode. Cooperating starters
//! cannot race between probing a stale socket, unlinking it, and publishing its replacement.
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};

use rustix::fs::{self as rfs, AtFlags, FileType, Mode, OFlags};
use rustix::io::Errno;
use rustix::net::{connect, SocketAddrUnix};

use crate::{Endpoint, IpcError};

/// Bind a listener in a 0700 directory owned by the effective user. If requested,
/// create missing directories privately. Existing directories keep their mode.
/// Only a refused connection to an owned socket permits stale-file recovery.
pub fn bind(endpoint: &Endpoint, create_parent: bool) -> Result<UnixListener, IpcError> {
    bind_in_layout(endpoint, create_parent, Path::new(crate::socket::RUN_ROOT))
}

fn bind_in_layout(
    endpoint: &Endpoint,
    create_parent: bool,
    run_root: &Path,
) -> Result<UnixListener, IpcError> {
    #[cfg(target_vendor = "apple")]
    let check_acl = |dir: &File| crate::darwin_acl::check(dir, true);
    #[cfg(not(target_vendor = "apple"))]
    let check_acl = |_: &File| Ok(());
    bind_in_layout_using(endpoint, create_parent, run_root, check_acl)
}

pub(super) fn bind_in_layout_using(
    endpoint: &Endpoint,
    create_parent: bool,
    run_root: &Path,
    check_acl: impl FnOnce(&File) -> io::Result<()>,
) -> Result<UnixListener, IpcError> {
    let path = endpoint.as_path();
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("missing socket directory"))?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("missing socket name"))?;
    let uid = rustix::process::geteuid().as_raw();
    check_directory(parent, uid, create_parent, run_root, 0)?;
    let dir = open_directory(parent, OFlags::RDONLY)?;
    // Hold the lock while verifying this exact directory and binding within it.
    dir.lock()?;
    let meta = dir.metadata()?;
    if meta.uid() != uid || meta.mode() & 0o7777 != 0o700 {
        return Err(permission(
            "socket directory must be owned by the effective user and mode 0700",
        )
        .into());
    }
    check_acl(&dir)?;
    let anchored = anchored_address(endpoint, &directory_reference(&dir, &meta)?, name)?;
    let listener = match UnixListener::bind(&anchored) {
        Ok(listener) => listener,
        Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
            recover_stale(&anchored, &dir, name, uid)?;
            UnixListener::bind(&anchored)?
        }
        Err(error) => return Err(error.into()),
    };
    set_private_mode(&dir, name)?;
    Ok(listener)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn set_private_mode(dir: &File, name: &OsStr) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::PermissionsExt;
    // Linux fchmodat without following symlinks is unavailable on older kernels.
    // Pin the node with O_PATH, then chmod that inode through procfs.
    let node = rfs::openat(
        dir,
        name,
        OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let stat = rfs::fstat(&node)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::Socket {
        return Err(permission("socket replaced during bind"));
    }
    fs::set_permissions(
        format!("/proc/self/fd/{}", node.as_raw_fd()),
        fs::Permissions::from_mode(0o600),
    )
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn set_private_mode(dir: &File, name: &OsStr) -> io::Result<()> {
    rfs::chmodat(
        dir,
        name,
        Mode::RUSR | Mode::WUSR,
        AtFlags::SYMLINK_NOFOLLOW,
    )
    .map_err(io::Error::from)
}

// AF_UNIX takes a pathname, not a dirfd. Address the open directory by kernel
// reference so a deployment rename cannot redirect the liveness probe or bind.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn directory_reference(dir: &File, _: &fs::Metadata) -> io::Result<PathBuf> {
    use std::os::fd::AsRawFd;
    Ok(PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd())))
}

#[cfg(target_vendor = "apple")]
fn directory_reference(_: &File, meta: &fs::Metadata) -> io::Result<PathBuf> {
    let path = PathBuf::from(format!("/.vol/{}/{}", meta.dev(), meta.ino()));
    let reference = fs::metadata(&path)?;
    if (meta.dev(), meta.ino()) != (reference.dev(), reference.ino()) {
        return Err(permission(
            "filesystem cannot address the open socket directory",
        ));
    }
    Ok(path)
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
fn directory_reference(_: &File, _: &fs::Metadata) -> io::Result<PathBuf> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "directory-anchored bind unavailable",
    ))
}

fn anchored_address(
    endpoint: &Endpoint,
    reference: &Path,
    name: &OsStr,
) -> Result<PathBuf, IpcError> {
    let address = reference.join(name);
    if address.as_os_str().as_encoded_bytes().len() > crate::socket::MAX_ENDPOINT_BYTES {
        return Err(IpcError::BadEndpoint {
            path: endpoint.display(),
            reason: "directory reference plus socket name exceeds sockaddr_un",
        });
    }
    Ok(address)
}

fn open_directory(path: &Path, access: OFlags) -> io::Result<File> {
    Ok(rfs::open(
        path,
        access | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?
    .into())
}

fn permission(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, reason)
}

/// Trust each path component before creating its child. Sticky temporary roots
/// protect entries owned by the effective user. Root-owned system aliases such
/// as macOS /var and /tmp lead to a separately checked directory chain.
fn check_directory(
    path: &Path,
    uid: u32,
    create: bool,
    run_root: &Path,
    links: usize,
) -> io::Result<()> {
    const MAX_LINKS: usize = 40;
    if links > MAX_LINKS {
        return Err(permission("too many socket directory symlinks"));
    }
    let mut prefix = std::path::PathBuf::new();
    for component in path.components() {
        prefix.push(component);
        let meta = match fs::symlink_metadata(&prefix) {
            Err(error) if error.kind() == io::ErrorKind::NotFound && create => {
                match fs::DirBuilder::new().mode(0o700).create(&prefix) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error),
                }
                fs::symlink_metadata(&prefix)?
            }
            result => result?,
        };
        if meta.is_symlink() {
            if prefix == path || prefix == run_root || meta.uid() != 0 {
                return Err(permission("untrusted socket directory symlink"));
            }
            let target = prefix.with_file_name(fs::read_link(&prefix)?);
            let suffix = path.strip_prefix(&prefix).map_err(io::Error::other)?;
            let resolved_root = run_root
                .strip_prefix(&prefix)
                .ok()
                .map(|rest| target.join(rest));
            return check_directory(
                &target.join(suffix),
                uid,
                create,
                resolved_root.as_deref().unwrap_or(run_root),
                links + 1,
            );
        }
        if (meta.uid() != uid || meta.mode() & 0o7777 != 0o700)
            && is_run_root(&prefix, &meta, run_root)?
        {
            return Err(permission(
                "IPC run root must be owned by the effective user and mode 0700",
            ));
        }
        if !meta.is_dir()
            || (meta.uid() != 0 && meta.uid() != uid)
            || (meta.mode() & 0o022 != 0 && meta.mode() & 0o1000 == 0)
        {
            return Err(permission("untrusted socket directory ancestor"));
        }
        #[cfg(target_vendor = "apple")]
        crate::darwin_acl::check(
            &open_directory(&prefix, crate::darwin_acl::SEARCH_ONLY)?,
            is_run_root(&prefix, &meta, run_root)?,
        )?;
    }
    Ok(())
}

fn is_run_root(path: &Path, meta: &fs::Metadata, run_root: &Path) -> io::Result<bool> {
    if path == run_root {
        return Ok(true);
    }
    // A relative system alias can spell the same run root using '..'. Compare
    // directory identity before deciding the ordinary ancestor policy suffices.
    match fs::metadata(run_root) {
        Ok(root) => Ok((meta.dev(), meta.ino()) == (root.dev(), root.ino())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn owned_socket(dir: &File, name: &OsStr, uid: u32) -> io::Result<rfs::Stat> {
    let stat = rfs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW).map_err(io::Error::from)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::Socket || stat.st_uid != uid {
        return Err(permission("existing entry is not an owned socket"));
    }
    Ok(stat)
}

fn recover_stale(anchored: &Path, dir: &File, name: &OsStr, uid: u32) -> Result<(), IpcError> {
    let before = owned_socket(dir, name, uid)?;
    let addr = SocketAddrUnix::new(anchored).map_err(io::Error::from)?;
    // A live stream endpoint reports a type mismatch to the datagram probe even
    // before listen or when the accept queue is full. It receives no connection.
    // Require refusal from both socket types before considering the inode stale.
    for probe in [
        tokio::net::UnixSocket::new_datagram,
        tokio::net::UnixSocket::new_stream,
    ] {
        let socket = probe()?;
        match connect(&socket, &addr) {
            Err(Errno::CONNREFUSED) => {}
            Ok(()) | Err(Errno::PROTOTYPE) => {
                return Err(io::Error::from(io::ErrorKind::AddrInUse).into())
            }
            Err(error) => return Err(io::Error::from(error).into()),
        }
    }
    let current = owned_socket(dir, name, uid)?;
    if (current.st_dev, current.st_ino) != (before.st_dev, before.st_ino) {
        return Err(io::Error::other("socket changed during bind").into());
    }
    rfs::unlinkat(dir, name, AtFlags::empty()).map_err(|e: Errno| IpcError::Io(e.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn validates_the_length_of_the_kernel_address_before_binding() {
        let name = "x".repeat(94);
        let endpoint = Endpoint::new(Path::new("/private").join(&name)).unwrap();
        assert!(matches!(
            anchored_address(&endpoint, Path::new("/proc/self/fd/100"), OsStr::new(&name)),
            Err(IpcError::BadEndpoint { .. })
        ));
    }

    #[test]
    fn the_run_root_itself_must_be_private() {
        let root = tempfile::tempdir().unwrap();
        let module = root.path().join("module");
        fs::DirBuilder::new().mode(0o700).create(&module).unwrap();
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o755)).unwrap();
        let endpoint = Endpoint::new(module.join("1.sock")).unwrap();
        // macOS temporary paths normally pass through the system /var alias.
        // Both the configured spelling and its resolved root have to be private.
        for run_root in [
            root.path().to_owned(),
            fs::canonicalize(root.path()).unwrap(),
        ] {
            assert!(
                matches!(bind_in_layout(&endpoint, true, &run_root), Err(IpcError::Io(e)) if e.kind() == io::ErrorKind::PermissionDenied)
            );
        }
        assert!(!endpoint.as_path().exists());
    }

    #[test]
    fn relative_alias_target_checks_the_same_run_root_inode() {
        let temp = tempfile::tempdir().unwrap();
        let run_root = temp.path().join("run");
        let alias_dir = temp.path().join("aliases");
        fs::create_dir(&run_root).unwrap();
        fs::create_dir(&alias_dir).unwrap();
        fs::set_permissions(&run_root, fs::Permissions::from_mode(0o755)).unwrap();
        let link = alias_dir.join("runtime");
        std::os::unix::fs::symlink("../run", &link).unwrap();
        // Start at the recursive check of a trusted link's target: a fixture
        // owned by a normal test user need not create a root-owned symlink.
        let expanded = link
            .with_file_name(fs::read_link(&link).unwrap())
            .join("module");
        let error = check_directory(
            &expanded,
            rustix::process::geteuid().as_raw(),
            true,
            &run_root,
            1,
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(!run_root.join("module").exists());
    }

    #[test]
    fn directory_reference_follows_the_open_directory_across_a_rename() {
        let root = tempfile::tempdir().unwrap();
        let before = root.path().join("before");
        let after = root.path().join("after");
        fs::DirBuilder::new().mode(0o700).create(&before).unwrap();
        let dir = File::open(&before).unwrap();
        let address = directory_reference(&dir, &dir.metadata().unwrap())
            .unwrap()
            .join("1.sock");
        fs::rename(&before, &after).unwrap();
        fs::DirBuilder::new().mode(0o700).create(&before).unwrap();
        let _listener = UnixListener::bind(&address).unwrap();
        assert!(after.join("1.sock").exists());
        assert!(!before.join("1.sock").exists());
        let name = OsStr::new("1.sock");
        let uid = rustix::process::geteuid().as_raw();
        assert!(owned_socket(&dir, name, uid.wrapping_add(1)).is_err());
        assert!(
            matches!(recover_stale(&address, &dir, name, uid), Err(IpcError::Io(e)) if e.kind() == io::ErrorKind::AddrInUse)
        );
        assert!(std::os::unix::net::UnixStream::connect(after.join("1.sock")).is_ok());
    }
}
