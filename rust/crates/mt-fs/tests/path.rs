use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};

use mt_fs::{read_capped, write_atomic, write_atomic_with, PathError, Root};

struct Fixture {
    dir: tempfile::TempDir,
    root: Root,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = Root::new(dir.path()).unwrap();
        Self { dir, root }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn write(&self, name: &str, contents: &str) {
        fs::create_dir_all(self.path(name).parent().unwrap()).unwrap();
        fs::write(self.path(name), contents).unwrap();
    }

    fn read(&self, relative: &str) -> Result<String, PathError> {
        let mut text = String::new();
        let mut file = self.root.resolve_existing(relative)?.open()?;
        file.read_to_string(&mut text)?;
        Ok(text)
    }
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn names(path: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(path)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn request_paths_are_cleaned_like_python() {
    let fixture = Fixture::new();
    fixture.write("etc/passwd", "inside");
    for path in [
        "etc/passwd",
        "/etc/passwd",
        "//etc/./passwd",
        "etc\\passwd",
        "e\0tc/passwd",
    ] {
        assert_eq!(fixture.read(path).unwrap(), "inside", "{path:?}");
    }
    for path in ["..", "../x", "a/../../b", "/../etc/passwd", "..\\..\\x"] {
        assert_eq!(fixture.read(path), Err(PathError::Escapes), "{path:?}");
    }
    for path in ["", "\0\0", "/", "."] {
        assert_eq!(fixture.read(path), Err(PathError::Empty), "{path:?}");
    }
    assert_eq!(fixture.read("missing/x"), Err(PathError::NotFound));
}

#[test]
fn links_may_point_anywhere_inside_the_root_but_not_outside() {
    let fixture = Fixture::new();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("secret"), "secret").unwrap();
    fixture.write("real/file", "x");
    symlink(fixture.path("real"), fixture.path("absolute")).unwrap();
    symlink("real/file", fixture.path("relative")).unwrap();
    symlink(outside.path(), fixture.path("escape")).unwrap();
    symlink(outside.path().join("secret"), fixture.path("leaf")).unwrap();

    assert_eq!(fixture.read("absolute/file").unwrap(), "x");
    assert_eq!(fixture.read("relative").unwrap(), "x");
    for path in ["escape/secret", "leaf"] {
        let error = fixture.read(path).unwrap_err();
        assert!(matches!(error, PathError::SymlinkEscape { .. }));
        let error = fixture.root.resolve_for_create(path).unwrap_err();
        assert!(matches!(error, PathError::SymlinkEscape { .. }));
        let error = fixture.root.resolve_path(&fixture.path(path)).unwrap_err();
        assert!(matches!(error, PathError::SymlinkEscape { .. }));
    }
    assert!(fixture.root.resolve_path(&fixture.path("relative")).is_ok());
}

#[test]
fn a_library_file_may_link_to_another_disk() {
    let other = tempfile::tempdir().unwrap();
    fs::write(other.path().join("movie.mkv"), "video").unwrap();
    let fixture = Fixture::new();
    fixture.write("library/local.mkv", "local");
    symlink(
        other.path().join("movie.mkv"),
        fixture.path("library/linked.mkv"),
    )
    .unwrap();
    // 媒体目录本身也可以是链接，数据库里存的是配置中的写法。
    symlink(fixture.path("library"), fixture.path("media")).unwrap();
    let root = Root::new(fixture.path("media")).unwrap();

    for name in ["media/linked.mkv", "media/local.mkv", "library/linked.mkv"] {
        assert!(
            root.open_library_file(&fixture.path(name)).is_ok(),
            "{name}"
        );
    }
    for name in ["media/../library/local.mkv", "other/local.mkv"] {
        let error = root.open_library_file(&fixture.path(name)).unwrap_err();
        assert_eq!(error, PathError::Escapes, "{name}");
    }
    let error = root
        .open_library_file(&fixture.path("media/none.mkv"))
        .unwrap_err();
    assert_eq!(error, PathError::NotFound);
}

#[test]
fn only_regular_files_are_opened() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.path("directory")).unwrap();
    let status = std::process::Command::new("mkfifo")
        .arg(fixture.path("pipe"))
        .status()
        .unwrap();
    assert!(status.success());
    for name in ["directory", "pipe"] {
        let error = fixture.read(name).unwrap_err();
        assert_eq!(error, PathError::Io(io::ErrorKind::InvalidInput), "{name}");
        assert!(fixture.root.open_library_file(&fixture.path(name)).is_err());
    }
}

#[test]
fn a_directory_replaced_after_resolution_does_not_redirect_access() {
    let fixture = Fixture::new();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("a"), "outside").unwrap();
    fixture.write("covers/a", "inside");
    let existing = fixture.root.resolve_existing("covers/a").unwrap();
    let new = fixture.root.resolve_for_create("covers/b/c").unwrap();

    fs::rename(fixture.path("covers"), fixture.path("moved")).unwrap();
    symlink(outside.path(), fixture.path("covers")).unwrap();

    assert_eq!(read_capped(&existing, 100).unwrap(), b"inside");
    write_atomic(&existing, b"changed").unwrap();
    write_atomic(&new.create_parent().unwrap(), b"new").unwrap();
    assert_eq!(fs::read(outside.path().join("a")).unwrap(), b"outside");
    assert_eq!(names(outside.path()), ["a"]);
    assert_eq!(fs::read(fixture.path("moved/a")).unwrap(), b"changed");
    assert_eq!(fs::read(fixture.path("moved/b/c")).unwrap(), b"new");
}

#[test]
fn a_file_replaced_by_a_link_after_resolution_is_not_followed() {
    let fixture = Fixture::new();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("secret"), "secret").unwrap();
    fixture.write("a", "inside");
    let target = fixture.root.resolve_existing("a").unwrap();
    fs::remove_file(fixture.path("a")).unwrap();
    symlink(outside.path().join("secret"), fixture.path("a")).unwrap();

    assert!(target.open().is_err());
    write_atomic(&target, b"new").unwrap();
    assert_eq!(fs::read(outside.path().join("secret")).unwrap(), b"secret");
    assert_eq!(fixture.read("a").unwrap(), "new");
}

#[test]
fn atomic_writes_keep_permissions_and_start_private() {
    let fixture = Fixture::new();
    let config = fixture.root.resolve_for_create("config.json").unwrap();
    write_atomic(&config, b"1").unwrap();
    assert_eq!(mode(&fixture.path("config.json")), 0o600);
    fs::set_permissions(
        fixture.path("config.json"),
        fs::Permissions::from_mode(0o640),
    )
    .unwrap();
    write_atomic(&config, b"2").unwrap();
    assert_eq!(mode(&fixture.path("config.json")), 0o640);
    assert_eq!(fixture.read("config.json").unwrap(), "2");

    let long = "长".repeat(80);
    let cover = fixture.root.resolve_for_create(&long).unwrap();
    write_atomic_with(&cover, 0o644, |file| file.write_all(b"jpeg")).unwrap();
    assert_eq!(mode(&fixture.path(&long)), 0o644);
    assert_eq!(names(fixture.dir.path()), ["config.json", long.as_str()]);
}

#[test]
fn a_failed_write_keeps_the_old_contents() {
    let fixture = Fixture::new();
    fixture.write("config.json", "old");
    let target = fixture.root.resolve_existing("config.json").unwrap();
    let error = write_atomic_with(&target, 0o600, |file| {
        file.write_all(b"half")?;
        Err(io::ErrorKind::StorageFull.into())
    })
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::StorageFull);
    assert_eq!(fixture.read("config.json").unwrap(), "old");
    assert_eq!(names(fixture.dir.path()), ["config.json"]);
}

#[test]
fn a_missing_parent_is_created_only_on_request() {
    let fixture = Fixture::new();
    let target = fixture.root.resolve_for_create("a/b/c").unwrap();
    let error = write_atomic(&target, b"x").unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    write_atomic(&target.create_parent().unwrap(), b"x").unwrap();
    assert_eq!(fixture.read("a/b/c").unwrap(), "x");
    let directory = fixture.root.resolve_for_create("d/e").unwrap();
    directory.create_dir_all().unwrap();
    assert!(fixture.path("d/e").is_dir());
}

#[test]
fn reads_are_capped() {
    let fixture = Fixture::new();
    fixture.write("big", &"x".repeat(1024));
    let target = fixture.root.resolve_existing("big").unwrap();
    assert_eq!(read_capped(&target, 1024).unwrap().len(), 1024);
    let error = read_capped(&target, 1023).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
}
