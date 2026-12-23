//! zip 解包（DIFF-120）。正常的包用 `zip` 生成，恶意的在它的基础上改字节。

use std::fs;
use std::io::{Cursor, Write};
use std::os::unix::fs::symlink;

use mt_fs::{extract_zip, ArchiveError, ExtractReport, Limits, Root};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

struct Fixture {
    _dir: tempfile::TempDir,
    root: Root,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = Root::new(dir.path()).unwrap();
        Self { _dir: dir, root }
    }

    fn extract(&self, zip: &[u8], limits: Limits) -> Result<ExtractReport, ArchiveError> {
        extract_zip(&mut Cursor::new(zip), &self.root, limits)
    }

    fn assert_empty(&self) {
        assert_eq!(fs::read_dir(self.root.as_path()).unwrap().count(), 0);
    }
}

/// 解包应当失败，并且什么都没写。
fn refused(zip: &[u8], limits: Limits) -> ArchiveError {
    let fixture = Fixture::new();
    let error = fixture.extract(zip, limits).unwrap_err();
    fixture.assert_empty();
    error
}

fn options() -> SimpleFileOptions {
    SimpleFileOptions::default()
}

fn stored() -> SimpleFileOptions {
    options().compression_method(CompressionMethod::Stored)
}

fn zip(files: &[(&str, &[u8])], options: SimpleFileOptions) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in files {
        if name.ends_with('/') {
            writer.add_directory(*name, options).unwrap();
        } else {
            writer.start_file(*name, options).unwrap();
            writer.write_all(data).unwrap();
        }
    }
    writer.finish().unwrap().into_inner()
}

/// 替换所有出现的地方；两边等长，所以偏移不变。
fn replaced(zip: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    assert_eq!(from.len(), to.len());
    let mut bytes = zip.to_vec();
    for at in positions(zip, from) {
        bytes[at..at + to.len()].copy_from_slice(to);
    }
    bytes
}

fn positions(bytes: &[u8], wanted: &[u8]) -> Vec<usize> {
    let windows = bytes.windows(wanted.len()).enumerate();
    let found: Vec<_> = windows.filter(|(_, part)| *part == wanted).collect();
    assert!(!found.is_empty(), "{wanted:?}");
    found.into_iter().map(|(at, _)| at).collect()
}

const LOCAL: &[u8] = b"PK\x03\x04";
const CENTRAL: &[u8] = b"PK\x01\x02";

/// 改写第一个 `header` 里偏移 `offset` 处的字段。
fn patched(zip: &[u8], header: &[u8], offset: usize, field: &[u8]) -> Vec<u8> {
    let at = positions(zip, header)[0] + offset;
    let mut bytes = zip.to_vec();
    bytes[at..at + field.len()].copy_from_slice(field);
    bytes
}

#[test]
fn a_plugin_package_extracts() {
    let files: &[(&str, &[u8])] = &[
        ("plugin.json", b"{}"),
        ("wasm/", b""),
        ("wasm/plugin.wasm", &[7; 5000]),
        ("说明/读我.txt", b"hi"),
    ];
    for options in [stored(), options()] {
        let fixture = Fixture::new();
        let report = fixture.extract(&zip(files, options), Limits::default());
        let expected = ExtractReport {
            files: 3,
            directories: 1,
            bytes: 5004,
        };
        assert_eq!(report.unwrap(), expected);
        let read = |name| fs::read(fixture.root.as_path().join(name)).unwrap();
        assert_eq!(read("wasm/plugin.wasm"), [7; 5000]);
        assert_eq!(read("说明/读我.txt"), b"hi");
    }
}

/// 有些打包工具边压缩边写，大小和校验和放在数据后面。
#[test]
fn a_streamed_package_extracts() {
    let mut writer = ZipWriter::new_stream(Vec::new());
    writer.start_file("plugin.json", options()).unwrap();
    writer.write_all(b"{\"a\": 1}").unwrap();
    let bytes = writer.finish().unwrap().into_inner();
    let report = Fixture::new().extract(&bytes, Limits::default()).unwrap();
    assert_eq!(report.bytes, 8);
}

#[test]
fn names_must_be_plain_relative_paths() {
    // 用等长的占位名生成，再改成 `zip` 不肯写的名字。
    for name in [
        "../a",
        "/etc",
        "a/..",
        "a\\..",
        "a//b",
        "./ab",
        "a/.",
        "a\0bc",
        "..",
        "/",
        "\\\\ab",
        "\u{fffd}a",
        "C:\\a",
    ] {
        let placeholder = "x".repeat(name.len());
        let bytes = zip(&[("ok", b"1"), (&placeholder, b"2")], stored());
        let bytes = replaced(&bytes, placeholder.as_bytes(), name.as_bytes());
        let error = refused(&bytes, Limits::default());
        assert!(
            matches!(error, ArchiveError::PathEscape { .. }),
            "{name:?}: {error:?}"
        );
    }
}

#[test]
fn two_members_cannot_share_a_name() {
    let twice = zip(&[("aa", b"1"), ("bb", b"2")], stored());
    let twice = replaced(&twice, b"bb", b"aa");
    let cases = [
        twice,
        zip(&[("a.json", b"1"), ("A.JSON", b"2")], stored()),
        zip(&[("Ä", b"1"), ("ä", b"2")], stored()),
        zip(&[("lib", b"1"), ("LIB/a", b"2")], stored()),
        zip(&[("lib/a", b"1"), ("lib", b"2")], stored()),
        zip(&[("lib/", b""), ("lib", b"2")], stored()),
    ];
    for bytes in cases {
        let error = refused(&bytes, Limits::default());
        assert!(matches!(error, ArchiveError::Duplicate), "{error:?}");
    }
    let fine = zip(&[("lib/a", b"1"), ("lib/", b""), ("lib/b", b"")], stored());
    Fixture::new().extract(&fine, Limits::default()).unwrap();
}

#[test]
fn links_and_special_files_are_refused() {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    writer.start_file("ok", options()).unwrap();
    writer.add_symlink("link", "/etc", options()).unwrap();
    let link = writer.finish().unwrap().into_inner();
    let file = zip(&[("a", b"")], stored());
    let mode = |mode: u32| patched(&file, CENTRAL, 38, &(mode << 16).to_le_bytes());
    let cases = [
        (link, "symlink"),
        (mode(0o120_777), "symlink"),
        (mode(0o010_644), "unsupported-entry"),
        (mode(0o020_644), "unsupported-entry"),
        (mode(0o140_644), "unsupported-entry"),
        (mode(0o040_755), "unsupported-entry"),
    ];
    for (bytes, expected) in cases {
        match refused(&bytes, Limits::default()) {
            ArchiveError::ForbiddenMemberType { kind, .. } => assert_eq!(kind, expected),
            other => panic!("{expected}: {other:?}"),
        }
    }
}

#[test]
fn a_link_already_in_the_target_is_not_followed_outside() {
    let fixture = Fixture::new();
    let outside = tempfile::tempdir().unwrap();
    symlink(outside.path(), fixture.root.as_path().join("lib")).unwrap();
    let error = fixture
        .extract(&zip(&[("lib/a", b"1")], stored()), Limits::default())
        .unwrap_err();
    assert!(
        matches!(error, ArchiveError::SymlinkEscape { .. }),
        "{error:?}"
    );
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
}

#[test]
fn encrypted_members_are_refused() {
    let bytes = zip(&[("a", b"1")], stored());
    let flag = [1, 0];
    let bytes = patched(&patched(&bytes, LOCAL, 6, &flag), CENTRAL, 8, &flag);
    let error = refused(&bytes, Limits::default());
    assert!(matches!(error, ArchiveError::Encrypted { .. }), "{error:?}");
}

#[test]
fn limits_apply_to_the_bytes_that_come_out() {
    let limits = Limits {
        max_total_bytes: 4096,
        max_member_bytes: 3000,
        ..Limits::default()
    };
    let sized = |sizes: &[usize]| {
        let data = vec![0; 1_000_000];
        let names = ["a", "b", "c"].iter().zip(sizes);
        let files: Vec<_> = names.map(|(name, size)| (*name, &data[..*size])).collect();
        zip(&files, options())
    };
    for sizes in [&[3000][..], &[3000, 1096], &[1000, 1000, 1000]] {
        let report = Fixture::new().extract(&sized(sizes), limits).unwrap();
        assert_eq!(report.bytes, sizes.iter().sum::<usize>() as u64);
    }
    for sizes in [&[3001][..], &[3000, 1097], &[1_000_000]] {
        let error = refused(&sized(sizes), limits);
        assert!(matches!(error, ArchiveError::TooLarge { .. }), "{error:?}");
    }

    // 两处头部都谎报解压后只有 10 字节。
    let bomb = sized(&[1_000_000]);
    let lie = 10_u32.to_le_bytes();
    let bomb = patched(&patched(&bomb, LOCAL, 22, &lie), CENTRAL, 24, &lie);
    let error = refused(&bomb, limits);
    assert!(
        matches!(
            error,
            ArchiveError::TooLarge { .. } | ArchiveError::Io(_) | ArchiveError::InvalidZip(_)
        ),
        "{error:?}"
    );
}

#[test]
fn too_many_members_are_refused() {
    let limits = Limits {
        max_members: 2,
        ..Limits::default()
    };
    let two = zip(&[("a/", b""), ("b", b"")], stored());
    Fixture::new().extract(&two, limits).unwrap();
    let three = zip(&[("a/", b""), ("b", b""), ("c", b"")], stored());
    let error = refused(&three, limits);
    assert!(
        matches!(error, ArchiveError::TooManyMembers { limit: 2 }),
        "{error:?}"
    );

    // 目录很大时，不等它全部读进内存就停下。
    let names: Vec<_> = (0..40_000).map(|index| format!("{index:0>60}")).collect();
    let files: Vec<_> = names.iter().map(|name| (name.as_str(), &b""[..])).collect();
    let error = refused(&zip(&files, stored()), limits);
    assert!(matches!(error, ArchiveError::InvalidZip(_)), "{error:?}");
}

#[test]
fn headers_that_disagree_are_refused() {
    let bytes = zip(&[("aa", b"11"), ("bb", b"22")], stored());
    let hidden = {
        // 中央目录只登记第二个成员，第一个只有自己的头部。
        let central = positions(&bytes, CENTRAL);
        let end = positions(&bytes, b"PK\x05\x06")[0];
        let size = u32::try_from(end - central[1]).unwrap();
        let start = u32::try_from(central[0]).unwrap();
        let mut hidden = bytes[..central[0]].to_vec();
        hidden.extend(&bytes[central[1]..end]);
        let mut tail = bytes[end..].to_vec();
        tail[8..12].copy_from_slice(&[1, 0, 1, 0]);
        tail[12..16].copy_from_slice(&size.to_le_bytes());
        tail[16..20].copy_from_slice(&start.to_le_bytes());
        hidden.extend(tail);
        hidden
    };
    let cases = [
        ("name", patched(&bytes, LOCAL, 30, b"zz")),
        ("size", patched(&bytes, LOCAL, 22, &9_u32.to_le_bytes())),
        ("checksum", patched(&bytes, LOCAL, 14, &[1; 4])),
        ("method", patched(&bytes, LOCAL, 8, &[8, 0])),
        ("hidden member", hidden),
        ("content", replaced(&bytes, b"11", b"12")),
        ("truncated", bytes[..bytes.len() - 10].to_vec()),
        ("cut in the middle", bytes[..40].to_vec()),
        ("tar", b"plugin.json\0\0\0".to_vec()),
        ("empty", Vec::new()),
    ];
    for (name, bytes) in cases {
        let error = refused(&bytes, Limits::default());
        assert!(
            matches!(error, ArchiveError::InvalidZip(_) | ArchiveError::Io(_)),
            "{name}: {error:?}"
        );
    }
}
