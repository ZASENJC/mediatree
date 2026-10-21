//! DIFF-055 against a **real gzip tar on disk** (task card C7).
//!
//! `src/archive.rs`'s unit tests build archives in memory, which is right for the
//! parsing rules but weak evidence for the security claim: the attack is about what
//! `extractall` does to the filesystem, not about what a `Cursor` returns. So this
//! test does the whole thing on disk:
//!
//! 1. Build `link -> <outside>` plus `link/escaped.txt` from
//!    `tools/diff_055_repro.py`'s fixture shape and write it as a real `.tar.gz`.
//! 2. Extract it with [`mt_fs::extract`].
//! 3. Assert the error names the symlink *and its target*, and that **no file
//!    exists outside the target directory**.
//!
//! The control is `tools/diff_055_repro.py`, which runs the same archive through the
//! frozen Python `_safe_extract_tar` (writes `outside/escaped.txt`, contents
//! `ESCAPED!`) and through the hardened version from `09-diff-registry.md` (lands
//! zero files). Same fixture, three implementations, so "Rust refuses it" is
//! comparable rather than self-referential.

#![cfg(unix)]

use std::path::{Path, PathBuf};

use mt_fs::{extract, extract_file, ArchiveError, Limits, Root};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "mt-fs-diff055-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Write the DIFF-055 archive as a real gzip-compressed tar.
///
/// The member names contain no `..`, so `tar-rs`'s builder accepts them - the attack
/// is not a malformed name, it is a well-formed name that goes through a link.
fn write_malicious_archive(path: &Path, outside: &Path) {
    use std::fs::File;
    use std::io::Write;

    let file = File::create(path).unwrap();
    // Cheap gzip: the fixture is a few hundred bytes, so the compression level is
    // irrelevant and `flate2`'s default would pull a feature flag through this crate.
    let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::none());
    let mut builder = tar::Builder::new(encoder);

    // 1. The symlink pointing outside the target.
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Symlink);
    header.set_size(0);
    header.set_mode(0o777);
    header.set_cksum();
    builder
        .append_link(&mut header, "link", outside)
        .expect("tar-rs accepts a symlink member with this name");

    // 2. A regular file written *through* that link.
    let payload = b"ESCAPED!";
    let mut header = tar::Header::new_gnu();
    header.set_size(payload.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    builder
        .append_data(&mut header, "link/escaped.txt", &payload[..])
        .expect("tar-rs accepts this member name");

    let encoder = builder.into_inner().unwrap();
    encoder.finish().unwrap().flush().unwrap();
}

#[test]
fn a_real_tar_with_a_symlink_escape_writes_nothing_outside() {
    let work = TempDir::new("escape");
    let target = work.path().join("target");
    let outside = work.path().join("outside");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::create_dir_all(&outside).unwrap();

    let archive_path = work.path().join("malicious.tar.gz");
    write_malicious_archive(&archive_path, &outside);

    // The archive really is the attack: it parses, and it contains both members.
    {
        let file = std::fs::File::open(&archive_path).unwrap();
        let decoder = flate2::read::GzDecoder::new(file);
        let mut archive = tar::Archive::new(decoder);
        let names: Vec<String> = archive
            .entries()
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                String::from_utf8_lossy(&entry.path_bytes()).to_string()
            })
            .collect();
        assert_eq!(
            names,
            vec!["link".to_string(), "link/escaped.txt".to_string()]
        );
    }

    let root = Root::new(&target).unwrap();
    let file = std::fs::File::open(&archive_path).unwrap();
    let decoder = flate2::read::GzDecoder::new(file);
    let archive = tar::Archive::new(decoder);

    let error = extract(archive, &root, Limits::default())
        .expect_err("a symlink member must abort the whole extraction");

    match &error {
        ArchiveError::ForbiddenMemberType { name, kind, target } => {
            assert_eq!(name, "link");
            assert_eq!(*kind, "symlink");
            // The linkname was resolved and reported - the step
            // `_safe_extract_tar` was missing, and the reason the error is
            // diagnosable rather than just "refused".
            let reported = target.as_deref().expect("the link target is reported");
            assert_eq!(reported, outside.as_path());
        }
        other => panic!("expected ForbiddenMemberType, got {other:?}"),
    }

    // THE assertion: the frozen Python writes `ESCAPED!` here (see
    // tools/diff_055_repro.py), so this is the line that proves the fix.
    assert!(
        !outside.join("escaped.txt").exists(),
        "symlink traversal wrote outside the target directory"
    );
    assert_eq!(
        std::fs::read_dir(&outside).unwrap().count(),
        0,
        "the escape destination is not empty"
    );
}

#[test]
fn nothing_is_written_at_all_before_the_validation_passes() {
    // Validation runs over the whole archive before the first write, so a hostile
    // archive that begins with legitimate files still lands nothing.
    let work = TempDir::new("partial");
    let target = work.path().join("target");
    let outside = work.path().join("outside");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::create_dir_all(&outside).unwrap();

    let archive_path = work.path().join("late-link.tar.gz");
    {
        use std::fs::File;

        let file = File::create(&archive_path).unwrap();
        let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::none());
        let mut builder = tar::Builder::new(encoder);

        // Three perfectly ordinary files first.
        for name in ["VERSION", "bin/mt-host", "modules/scan/module.json"] {
            let mut header = tar::Header::new_gnu();
            header.set_size(2);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, name, &b"ok"[..]).unwrap();
        }
        // Then the attack.
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        header.set_mode(0o777);
        header.set_cksum();
        builder.append_link(&mut header, "late", &outside).unwrap();

        builder.into_inner().unwrap().finish().unwrap();
    }

    // `extract_file` validates every member first, then writes; the streaming
    // `extract` validates one member at a time and would leave the three ordinary
    // files behind. The updater uses the atomic form, so that is what is asserted.
    let root = Root::new(&target).unwrap();
    assert!(extract_file(&archive_path, &root, Limits::default()).is_err());

    assert_eq!(
        std::fs::read_dir(&target).unwrap().count(),
        0,
        "a file landed inside the target even though validation failed"
    );
}

#[test]
fn a_pre_existing_symlink_in_the_target_is_not_traversed() {
    // The second half of DIFF-055: even if the archive has no link member, a link
    // that is already inside the staging directory must not be followed. This is the
    // "staging directory was tampered with between two updates" case.
    let work = TempDir::new("preexisting");
    let target = work.path().join("target");
    let outside = work.path().join("outside");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, target.join("covers")).unwrap();

    let archive_path = work.path().join("through-existing-link.tar.gz");
    {
        use std::fs::File;

        let file = File::create(&archive_path).unwrap();
        let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::none());
        let mut builder = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();
        header.set_size(5);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, "covers/pwned.txt", &b"pwned"[..])
            .unwrap();
        builder.into_inner().unwrap().finish().unwrap();
    }

    let root = Root::new(&target).unwrap();
    let file = std::fs::File::open(&archive_path).unwrap();
    let decoder = flate2::read::GzDecoder::new(file);
    let archive = tar::Archive::new(decoder);

    let error = extract(archive, &root, Limits::default()).unwrap_err();
    assert!(
        matches!(error, ArchiveError::SymlinkEscape { .. }),
        "got {error:?}"
    );
    assert!(!outside.join("pwned.txt").exists());
}
