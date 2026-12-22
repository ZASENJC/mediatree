//! 解包：恶意归档用手写的头部构造，`tar` 的 builder 不肯生成 `..` 这类名字。

use std::fs;
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};

use mt_fs::{extract_archive, extract_file, ArchiveError, ExtractReport, Limits, Root};

struct Fixture {
    dir: tempfile::TempDir,
    root: Root,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("out")).unwrap();
        let root = Root::new(dir.path().join("out")).unwrap();
        Self { dir, root }
    }

    fn out(&self, name: &str) -> PathBuf {
        self.root.as_path().join(name)
    }

    fn extract(&self, tar: &Tar) -> Result<ExtractReport, ArchiveError> {
        self.extract_with(tar, Limits::default())
    }

    fn extract_with(&self, tar: &Tar, limits: Limits) -> Result<ExtractReport, ArchiveError> {
        extract_archive(&mut Cursor::new(tar.finish()), &self.root, limits)
    }

    fn assert_empty(&self) {
        assert_eq!(fs::read_dir(self.root.as_path()).unwrap().count(), 0);
    }
}

#[derive(Default)]
struct Tar(Vec<u8>);

impl Tar {
    fn member(mut self, kind: u8, name: &str, link: &str, mode: u32, data: &[u8]) -> Self {
        let mut header = [0_u8; 512];
        header[..name.len()].copy_from_slice(name.as_bytes());
        header[100..108].copy_from_slice(format!("{mode:07o}\0").as_bytes());
        header[108..124].copy_from_slice(b"0000000\x000000000\0");
        header[124..136].copy_from_slice(format!("{:011o}\0", data.len()).as_bytes());
        header[136..148].copy_from_slice(b"00000000000\0");
        header[148..156].fill(b' ');
        header[156] = kind;
        header[157..157 + link.len()].copy_from_slice(link.as_bytes());
        header[257..265].copy_from_slice(b"ustar\x0000");
        let checksum: u32 = header.iter().map(|byte| u32::from(*byte)).sum();
        header[148..156].copy_from_slice(format!("{checksum:06o}\0 ").as_bytes());
        self.0.extend(header);
        self.0.extend(data);
        self.0.resize(self.0.len().next_multiple_of(512), 0);
        self
    }

    fn file(self, name: &str, data: &[u8]) -> Self {
        self.member(b'0', name, "", 0o644, data)
    }

    fn pax(self, key: &str, value: &[u8]) -> Self {
        // 记录开头的长度把自己也算在内。
        let body = key.len() + value.len() + 3;
        let mut length = body + 1;
        while length != body + length.to_string().len() {
            length = body + length.to_string().len();
        }
        let mut record = format!("{length} {key}=").into_bytes();
        record.extend(value);
        record.push(b'\n');
        self.member(b'x', "pax", "", 0o644, &record)
    }

    fn finish(&self) -> Vec<u8> {
        let mut bytes = self.0.clone();
        bytes.extend([0; 1024]);
        bytes
    }
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

#[test]
fn a_package_tree_extracts_from_a_gzip_file() {
    let fixture = Fixture::new();
    let tar = Tar::default()
        .member(b'5', "./", "", 0o755, b"")
        .file("./VERSION", b"1.0.0")
        .member(b'0', "./bin/mt-host", "", 0o4777, b"#!")
        .member(b'5', "./empty/", "", 0o755, b"");
    let archive = fixture.dir.path().join("package.tar.gz");
    fs::write(&archive, gzip(&tar.finish())).unwrap();

    let report = extract_file(&archive, &fixture.root, Limits::default()).unwrap();
    let expected = ExtractReport {
        files: 2,
        directories: 2,
        bytes: 7,
    };
    assert_eq!(report, expected);
    assert_eq!(fs::read(fixture.out("VERSION")).unwrap(), b"1.0.0");
    assert_eq!(mode(&fixture.out("VERSION")), 0o644);
    assert_eq!(mode(&fixture.out("bin/mt-host")), 0o755);
    assert!(fixture.out("empty").is_dir());
}

#[test]
fn names_that_leave_the_target_are_refused() {
    for name in ["../a", "/etc/a", "a/../../b", "a\\..\\..\\b", ""] {
        let fixture = Fixture::new();
        let error = fixture
            .extract(&Tar::default().file("ok", b"1").file(name, b"x"))
            .unwrap_err();
        assert!(
            matches!(error, ArchiveError::PathEscape { .. }),
            "{name:?}: {error:?}"
        );
        fixture.assert_empty();
    }
}

#[test]
fn links_and_devices_are_refused_before_anything_is_written() {
    for (kind, label) in [
        (b'1', "hardlink"),
        (b'2', "symlink"),
        (b'3', "character-device"),
        (b'6', "fifo"),
        (b'7', "unsupported-entry"),
    ] {
        let fixture = Fixture::new();
        let tar = Tar::default()
            .file("ok", b"1")
            .member(kind, "link", "/outside", 0o777, b"")
            .file("link/escaped.txt", b"ESCAPED!");
        match fixture.extract(&tar).unwrap_err() {
            ArchiveError::ForbiddenMemberType { kind, target, .. } => {
                assert_eq!(kind, label);
                assert_eq!(target, Some(PathBuf::from("/outside")));
            }
            other => panic!("{label}: {other:?}"),
        }
        fixture.assert_empty();
    }
}

#[test]
fn a_link_already_in_the_target_is_not_followed_outside() {
    let fixture = Fixture::new();
    let outside = tempfile::tempdir().unwrap();
    symlink(outside.path(), fixture.out("covers")).unwrap();
    let error = fixture
        .extract(&Tar::default().file("covers/a", b"x"))
        .unwrap_err();
    assert!(
        matches!(error, ArchiveError::SymlinkEscape { .. }),
        "{error:?}"
    );
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
}

#[test]
fn limits_apply_to_the_size_that_is_written() {
    let limits = Limits {
        max_total_bytes: 4096,
        max_member_bytes: 3000,
        ..Limits::default()
    };
    // PAX 扩展声明的大小优先于头部里的大小。
    let oversized = |size: usize| {
        let mut tar = Tar::default().pax("size", size.to_string().as_bytes());
        let header = Tar::default().file("big", b"").0;
        tar.0.extend(header);
        tar.0.extend(vec![7; size.next_multiple_of(512)]);
        tar
    };
    let refused = |tar: &Tar| {
        let fixture = Fixture::new();
        let error = fixture.extract_with(tar, limits).unwrap_err();
        assert!(matches!(error, ArchiveError::TooLarge { .. }), "{error:?}");
        fixture.assert_empty();
    };
    let accepted = |tar: &Tar, bytes: u64| {
        let report = Fixture::new().extract_with(tar, limits).unwrap();
        assert_eq!(report.bytes, bytes);
    };

    accepted(&oversized(3000), 3000);
    refused(&oversized(3001));
    accepted(&oversized(3000).file("rest", &[0; 1096]), 4096);
    refused(&oversized(3000).file("rest", &[0; 1097]));
}

#[test]
fn too_many_members_are_refused() {
    let limits = Limits {
        max_members: 2,
        ..Limits::default()
    };
    let two = Tar::default().file("a", b"").file("b", b"");
    assert_eq!(Fixture::new().extract_with(&two, limits).unwrap().files, 2);
    let fixture = Fixture::new();
    let error = fixture
        .extract_with(&two.file("c", b""), limits)
        .unwrap_err();
    assert!(matches!(error, ArchiveError::TooManyMembers { limit: 2 }));
    fixture.assert_empty();
}

/// 记录读了多少字节。
struct Counting<R>(R, u64);

impl<R: Read> Read for Counting<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.0.read(buffer)?;
        self.1 += read as u64;
        Ok(read)
    }
}

impl<R: Seek> Seek for Counting<R> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.0.seek(position)
    }
}

#[test]
fn oversized_metadata_stops_the_parser_early() {
    let megabyte = 1024 * 1024;
    let comment = vec![b'x'; 16 * megabyte];
    let long_name = Tar::default().member(b'L', "././@LongLink", "", 0o644, &comment);
    for tar in [Tar::default().pax("comment", &comment), long_name] {
        let fixture = Fixture::new();
        let mut source = Counting(Cursor::new(tar.file("a", b"x").finish()), 0);
        let error = extract_archive(&mut source, &fixture.root, Limits::default()).unwrap_err();
        assert!(matches!(error, ArchiveError::MetadataTooLarge), "{error:?}");
        assert!(source.1 <= megabyte as u64 + 2, "read {}", source.1);
        fixture.assert_empty();
    }

    let modest = Tar::default().pax("comment", &comment[..megabyte / 2]);
    Fixture::new().extract(&modest.file("a", b"x")).unwrap();
}

/// 第二遍读到的是另一份内容，模拟归档在检查之后被改写。
struct Swapped {
    versions: Vec<Vec<u8>>,
    current: Cursor<Vec<u8>>,
}

impl Read for Swapped {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.current.read(buffer)
    }
}

impl Seek for Swapped {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        // 每一遍开头回到起点两次：探测 gzip 前后各一次。
        if let Some(next) = self.versions.pop() {
            self.current = Cursor::new(next);
        }
        self.current.seek(position)
    }
}

#[test]
fn an_archive_changed_between_the_passes_is_an_error() {
    let checked = Tar::default().file("a", b"1").file("b", b"2");
    for changed in [
        Tar::default().file("a", b"1"),
        Tar::default().file("a", b"1").file("c", b"2"),
        Tar::default().file("a", b"1").file("b", b"22"),
        Tar::default()
            .file("a", b"1")
            .file("b", b"2")
            .file("c", b"3"),
    ] {
        let (first, second) = (checked.finish(), changed.finish());
        let mut source = Swapped {
            versions: vec![second.clone(), second, first.clone(), first],
            current: Cursor::default(),
        };
        let error =
            extract_archive(&mut source, &Fixture::new().root, Limits::default()).unwrap_err();
        assert!(matches!(error, ArchiveError::Changed), "{error:?}");
    }
}

#[test]
fn a_truncated_archive_is_an_error() {
    let fixture = Fixture::new();
    let mut bytes = Tar::default().file("a", &[1; 2000]).finish();
    bytes.truncate(1500);
    let error =
        extract_archive(&mut Cursor::new(bytes), &fixture.root, Limits::default()).unwrap_err();
    assert!(matches!(error, ArchiveError::Io(_)), "{error:?}");
    fixture.assert_empty();
}

#[test]
fn overwriting_a_file_leaves_its_other_names_alone() {
    let fixture = Fixture::new();
    let shared = fixture.dir.path().join("shared");
    fs::write(&shared, "original").unwrap();
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o600)).unwrap();
    fs::hard_link(&shared, fixture.out("tool")).unwrap();

    let tar = Tar::default().member(b'0', "tool", "", 0o755, b"new");
    fixture.extract(&tar).unwrap();
    assert_eq!(fs::read(fixture.out("tool")).unwrap(), b"new");
    assert_eq!(mode(&fixture.out("tool")), 0o755);
    assert_eq!(fs::read(&shared).unwrap(), b"original");
    assert_eq!(mode(&shared), 0o600);
}
