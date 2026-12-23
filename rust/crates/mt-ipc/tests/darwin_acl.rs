#![cfg(target_os = "macos")]

use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::Command;

use mt_ipc::{bind, Endpoint, IpcError};

fn add_acl(directory: &Path, rule: &str) {
    // The fixture's enclosing private directory is never shared or modified.
    let status = Command::new("/bin/chmod")
        .args(["+a", rule])
        .arg(directory)
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn acl_namespace_grants_preserve_existing_node_and_prevent_creation() {
    let private = tempfile::tempdir().unwrap();
    for on_parent in [true, false] {
        let ancestor = private
            .path()
            .join(if on_parent { "direct" } else { "indirect" });
        let parent = ancestor.join("module");
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&parent)
            .unwrap();
        let endpoint = Endpoint::new(parent.join("1.sock")).unwrap();
        drop(UnixListener::bind(endpoint.as_path()).unwrap());
        let original = fs::symlink_metadata(endpoint.as_path()).unwrap();
        add_acl(
            if on_parent { &parent } else { &ancestor },
            "everyone allow add_file",
        );
        for path in [
            endpoint.clone(),
            Endpoint::new(parent.join("2.sock")).unwrap(),
        ] {
            assert!(
                matches!(bind(&path, false), Err(IpcError::Io(e)) if e.kind() == io::ErrorKind::PermissionDenied)
            );
        }
        let kept = fs::symlink_metadata(endpoint.as_path()).unwrap();
        assert_eq!((original.dev(), original.ino()), (kept.dev(), kept.ino()));
        assert!(!parent.join("2.sock").exists());
    }
}

#[test]
fn owner_grant_and_search_only_ancestor_allow_binding() {
    use std::os::unix::fs::PermissionsExt;
    let private = tempfile::tempdir().unwrap();
    let ancestor = private.path().join("searchable");
    let parent = ancestor.join("module");
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&parent)
        .unwrap();
    let user = Command::new("/usr/bin/id").arg("-un").output().unwrap();
    assert!(user.status.success());
    let user = std::str::from_utf8(&user.stdout).unwrap().trim();
    add_acl(&parent, &format!("user:{user} allow add_file"));
    fs::set_permissions(&ancestor, fs::Permissions::from_mode(0o111)).unwrap();
    let endpoint = Endpoint::new(parent.join("1.sock")).unwrap();
    let result = bind(&endpoint, false);
    fs::set_permissions(&ancestor, fs::Permissions::from_mode(0o700)).unwrap();
    let _listener = result.unwrap();
    assert!(std::os::unix::net::UnixStream::connect(endpoint.as_path()).is_ok());
}

#[test]
fn readattr_only_acl_allows_private_listener() {
    let private = tempfile::tempdir().unwrap();
    let parent = private.path().join("module");
    fs::DirBuilder::new().mode(0o700).create(&parent).unwrap();
    add_acl(&parent, "everyone allow readattr");
    let endpoint = Endpoint::new(parent.join("1.sock")).unwrap();
    let _listener = bind(&endpoint, false).unwrap();
    assert!(std::os::unix::net::UnixStream::connect(endpoint.as_path()).is_ok());
}
