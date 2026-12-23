use super::*;
use crate::{bind::bind_in_layout_using, Endpoint, IpcError};
use std::cell::Cell;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};

// Match Darwin's native failure convention at the syscall boundary. The test
// replaces only fstatx_np; snapshot allocation, errno capture and binding are real.
extern "C" fn missing_attributes(_: c_int, _: *mut rustix::fs::Stat, _: *mut c_void) -> c_int {
    extern "C" {
        fn __error() -> *mut c_int;
    }
    // SAFETY: Darwin __error() returns this thread's writable errno slot.
    #[allow(unsafe_code)]
    unsafe {
        *__error() = rustix::io::Errno::NOENT.raw_os_error();
    }
    -1
}

#[test]
fn confirmed_absence_allows_bind_but_an_enoent_query_preserves_the_node() {
    let temp = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let root = temp.path();
    let root_meta = fs::metadata(root).unwrap();
    let endpoint = Endpoint::new(root.join("1.sock")).unwrap();
    let checked = Cell::new(0);
    let bind = |fail| {
        bind_in_layout_using(&endpoint, false, root, |dir| {
            let meta = dir.metadata()?;
            assert_eq!((meta.dev(), meta.ino()), (root_meta.dev(), root_meta.ino()));
            checked.set(checked.get() + 1);
            if fail {
                return check_with(dir, true, missing_attributes);
            }
            let snapshot = FileSecurity::read(dir, filesec::fstatx_np)?;
            assert!(
                snapshot.acl()?.is_none(),
                "fixture must have no extended ACL"
            );
            check(dir, true)
        })
    };

    // No listener or directory entry exists yet. A failed read may not create one.
    let error = bind(true).unwrap_err();
    assert!(
        matches!(error, IpcError::Io(ref e) if e.raw_os_error() == Some(rustix::io::Errno::NOENT.raw_os_error()))
    );
    assert!(!endpoint.as_path().exists());

    // Keep an explicitly stale socket. A successful absent result would reclaim
    // it; the same ENOENT query failure must leave its inode and mode untouched.
    drop(UnixListener::bind(endpoint.as_path()).unwrap());
    let before = fs::symlink_metadata(endpoint.as_path()).unwrap();
    assert!(matches!(bind(true), Err(IpcError::Io(e)) if e.kind() == io::ErrorKind::NotFound));
    let after = fs::symlink_metadata(endpoint.as_path()).unwrap();
    assert_eq!(
        (before.dev(), before.ino(), before.mode()),
        (after.dev(), after.ino(), after.mode())
    );
    let listener = bind(false).unwrap();
    let _client = UnixStream::connect(endpoint.as_path()).unwrap();
    assert!(listener.accept().is_ok());
    assert_eq!(checked.get(), 3);
}
