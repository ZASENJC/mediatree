//! Archive member validation and safe extraction (DIFF-055 / DIFF-066).
//!
//! # The bug this module exists to fix
//!
//! `updater.py:1007-1016` (`_safe_extract_tar`) checks each member like this:
//!
//! ```text
//! for member in tar.getmembers():
//!     if not (target / member.name).resolve().is_relative_to(target.resolve()):
//!         raise ValueError(...)
//! tar.extractall(target)          # <-- the bug
//! ```
//!
//! Every `member.name` passes, and then `extractall` **follows the symlinks it
//! has already written**. An archive containing
//!
//! ```text
//! link          -> /tmp/outside        (SYMTYPE, name and linkname both "look" fine)
//! link/escaped.txt   "ESCAPED!"        (a normal member)
//! ```
//!
//! writes `/tmp/outside/escaped.txt` even though no single member name escapes.
//! The coordinator reproduced this against the real Python code
//! (`09-diff-registry.md` DIFF-055).
//!
//! `_safe_restore_members` (`routers/backup.py:77-90`) does not have the bug
//! because it **rejects `issym()` / `islnk()` / `isdev()` before checking paths**.
//! That ordering is the fix, and it is why [`extract`] takes no "allow links"
//! option: an application package and a backup archive are both plain file trees,
//! so a link is never legitimate, and a policy knob would only create a way to
//! turn the bug back on.
//!
//! Three defences are applied per member, in this order:
//!
//! 1. **Type**: directories and regular files only. Symlinks, hardlinks,
//!    character/block devices and FIFOs are refused. This is the check that
//!    actually stops DIFF-055, because with no link on disk there is nothing to
//!    follow.
//! 2. **Path**: `member.path()` is resolved textually against the root and must
//!    stay inside (`mt_fs::clean_untrusted` + canonical parent check).
//! 3. **Link target**: even for the rejected link types, `member.link_name()` is
//!    resolved and reported, so the error names the escape and a future change
//!    that allowed links could not silently skip it.
//!
//! On top of that, DIFF-066 caps the archive before writing anything: member count
//! and unpacked byte total, because `_safe_restore_members` has no limit at all and
//! B10 measured a 51 KB archive expanding to 50 MiB (`archive.compression_bomb`).

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use crate::path::{PathError, Root};

/// Why an archive was refused.
#[derive(Debug)]
pub enum ArchiveError {
    /// The member is a symlink, hardlink, device, FIFO or anything else that is not
    /// a directory or a regular file. `target` is the resolved link target when the
    /// member is a link, which is what makes DIFF-055 diagnosable.
    ForbiddenMemberType {
        /// Member name as recorded in the archive.
        name: String,
        /// `symlink`, `hardlink`, `character-device`, ... .
        kind: &'static str,
        /// Resolved `linkname`, for symlink and hardlink members.
        target: Option<PathBuf>,
    },
    /// The member name itself escapes the root (`../`, absolute, `..` through a
    /// normal component).
    PathEscape {
        /// Member name as recorded in the archive.
        name: String,
        /// What went wrong.
        source: PathError,
    },
    /// Resolving the member's parent produced a path outside the root, which means
    /// a directory inside the root is a symlink pointing out.
    SymlinkEscape {
        /// Member name as recorded in the archive.
        name: String,
        /// The resolved path.
        resolved: PathBuf,
    },
    /// More members than the configured maximum (DIFF-066).
    TooManyMembers {
        /// Limit that was hit.
        limit: usize,
    },
    /// The declared unpacked size exceeds the configured maximum (DIFF-066).
    TooLarge {
        /// Member that crossed the limit.
        name: String,
        /// Cumulative size including this member.
        total: u64,
        /// Limit that was hit.
        limit: u64,
    },
    /// The archive is not readable as an archive.
    Io(io::Error),
}

impl std::fmt::Display for ArchiveError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ForbiddenMemberType { name, kind, target } => match target {
                Some(target) => write!(
                    formatter,
                    "archive member {name:?} is a {kind} pointing at {}; links are not allowed",
                    target.display()
                ),
                None => write!(
                    formatter,
                    "archive member {name:?} is a {kind}; links and devices are not allowed"
                ),
            },
            Self::PathEscape { name, source } => {
                write!(
                    formatter,
                    "archive member {name:?} is not a safe path: {source}"
                )
            }
            Self::SymlinkEscape { name, resolved } => write!(
                formatter,
                "archive member {name:?} would be written to {}, outside the target directory",
                resolved.display()
            ),
            Self::TooManyMembers { limit } => {
                write!(formatter, "archive has more than the {limit} member limit")
            }
            Self::TooLarge { name, total, limit } => write!(
                formatter,
                "archive exceeds the {limit} byte limit at member {name:?} ({total} bytes)"
            ),
            Self::Io(error) => write!(formatter, "cannot read the archive: {error}"),
        }
    }
}

impl std::error::Error for ArchiveError {}

/// Limits applied before anything is written (DIFF-066).
///
/// Defaults follow the suggestion in `09-diff-registry.md`: 100 000 members and
/// 2 GiB unpacked. Callers whose archives are known to be small should lower them.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Maximum number of members, including directories.
    pub max_members: usize,
    /// Maximum sum of all member sizes, unpacked.
    pub max_total_bytes: u64,
    /// Maximum size of a single member.
    pub max_member_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_members: 100_000,
            max_total_bytes: 2 * 1024 * 1024 * 1024,
            max_member_bytes: 1024 * 1024 * 1024,
        }
    }
}

/// What was written.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ExtractReport {
    /// Number of regular files written.
    pub files: usize,
    /// Number of directories created.
    pub directories: usize,
    /// Total bytes written.
    pub bytes: u64,
}

/// A validated member, resolved against the root.
#[derive(Debug, Clone)]
pub struct ValidatedMember {
    /// Member name as recorded in the archive.
    pub name: String,
    /// Confined destination path plus the directory flag.
    pub destination: PathBuf,
    /// Is this a directory (as opposed to a regular file)?
    pub is_directory: bool,
    /// Declared size in bytes (0 for directories).
    pub size: u64,
    /// The `mode` bits the archive records for this member.
    ///
    /// Kept because an application package ships **executables** (`bin/mod-catalog`,
    /// `bin/mt-host`) and a plain `0644` write turns every one of them into a file
    /// the host cannot `exec` (P1 report §3.1 defect 6: the first real package swap
    /// failed with `EACCES` and looked like "the engine cannot start modules").
    pub mode: u32,
}

fn entry_kind_label(entry_type: tar::EntryType) -> &'static str {
    if entry_type.is_symlink() {
        "symlink"
    } else if entry_type.is_hard_link() {
        "hardlink"
    } else if entry_type.is_character_special() {
        "character-device"
    } else if entry_type.is_block_special() {
        "block-device"
    } else if entry_type.is_fifo() {
        "fifo"
    } else if entry_type.is_dir() {
        "directory"
    } else if entry_type.is_file() {
        "regular-file"
    } else {
        "unsupported-entry"
    }
}

/// Validate one member without touching the filesystem.
///
/// Returns `Ok(Some(member))` for a directory or regular file inside `root`, and
/// refuses everything else. Kept separate from [`extract`] so validation can be
/// unit-tested on an in-memory archive and so the two-pass shape of
/// `_safe_restore_members` (validate everything, then write) stays available.
pub fn validate_member<R: Read>(
    root: &Root,
    entry: &mut tar::Entry<'_, R>,
) -> Result<ValidatedMember, ArchiveError> {
    let header = entry.header();
    let entry_type = header.entry_type();
    let name = String::from_utf8_lossy(&entry.path_bytes()).to_string();

    // 1. Type first, exactly like `_safe_restore_members` (backup.py:81-83). A link
    //    is refused before its name is even looked at, because the danger is the
    //    link existing on disk for a later member to traverse.
    if !(entry_type.is_dir() || entry_type.is_file()) {
        let target = entry
            .link_name()
            .ok()
            .flatten()
            .map(|target| target.into_owned());
        return Err(ArchiveError::ForbiddenMemberType {
            name,
            kind: entry_kind_label(entry_type),
            target,
        });
    }

    // 2. Absolute names are refused outright rather than relativised. The media
    //    path helper *does* relativise (`/api/media//etc/passwd` means "the file
    //    named etc/passwd inside the root"), but an archive member beginning with
    //    `/` has no legitimate reading in an application package or a backup, and
    //    `_safe_extract_tar` refuses it too.
    if name.starts_with('/') || Path::new(&name).is_absolute() {
        return Err(ArchiveError::PathEscape {
            name,
            source: PathError::Escapes,
        });
    }

    // 3. Containment, walking every existing component so a symlink anywhere on the
    //    way is followed and judged. Missing directories are allowed: `bin/mt-host`
    //    is validated before `bin/` exists.
    let contained = root
        .resolve_for_create(&name)
        .map_err(|source| match source {
            PathError::SymlinkEscape { resolved, .. } => ArchiveError::SymlinkEscape {
                name: name.clone(),
                resolved,
            },
            other => ArchiveError::PathEscape {
                name: name.clone(),
                source: other,
            },
        })?;

    Ok(ValidatedMember {
        name,
        destination: contained.into_path(),
        is_directory: entry_type.is_dir(),
        size: header.size().unwrap_or(0),
        mode: header.mode().unwrap_or(0),
    })
}

/// Extract a tar archive from a **path**, validating every member before writing any.
///
/// The archive is opened twice: once to validate every member and both totals, once
/// to write. Opening twice rather than seeking backwards is what lets a gzip stream
/// be handled - `flate2`'s decoder is not `Seek`. The cost is one extra read of a
/// local file; the benefit is that a malicious archive is refused *before* a single
/// byte lands, which matters because `_safe_restore_members` raises its 400 only
/// while iterating (and by then the caller has already closed the connection pool,
/// `backup.py:113-117`).
///
/// `open` is called twice with the same path, so a caller that can be raced should
/// pass a path inside a directory nobody else can write (the staging directory the
/// updater owns).
pub fn extract_file<P: AsRef<Path>>(
    archive_path: P,
    root: &Root,
    limits: Limits,
) -> Result<ExtractReport, ArchiveError> {
    let archive_path = archive_path.as_ref();

    // Pass 1: validate every member and the running totals. Nothing is written.
    validate_all(archive_path, root, limits)?;

    // Pass 2: write the members that already passed validation, in archive order.
    // Each destination comes from pass 2's own validation, so no path is ever derived
    // from untrusted data at write time.
    write_all(archive_path, root, limits)
}

/// Validate an archive without writing anything.
///
/// Useful on its own: a caller can refuse a bad upload before it decides where the
/// staging directory goes.
pub fn validate_all<P: AsRef<Path>>(
    archive_path: P,
    root: &Root,
    limits: Limits,
) -> Result<Vec<ValidatedMember>, ArchiveError> {
    if detect_gzip(archive_path.as_ref())? {
        let file = fs::File::open(archive_path.as_ref()).map_err(ArchiveError::Io)?;
        let decoder = flate2::read::GzDecoder::new(file);
        validate_stream(tar::Archive::new(decoder), root, limits)
    } else {
        let file = fs::File::open(archive_path.as_ref()).map_err(ArchiveError::Io)?;
        validate_stream(tar::Archive::new(file), root, limits)
    }
}

fn validate_stream<R: Read>(
    mut archive: tar::Archive<R>,
    root: &Root,
    limits: Limits,
) -> Result<Vec<ValidatedMember>, ArchiveError> {
    let mut validated: Vec<ValidatedMember> = Vec::new();
    let mut total: u64 = 0;
    let entries = archive.entries().map_err(ArchiveError::Io)?;
    for (index, entry) in entries.enumerate() {
        let mut entry = entry.map_err(ArchiveError::Io)?;
        if index >= limits.max_members {
            return Err(ArchiveError::TooManyMembers {
                limit: limits.max_members,
            });
        }
        let member = validate_member(root, &mut entry)?;
        if member.size > limits.max_member_bytes {
            return Err(ArchiveError::TooLarge {
                name: member.name.clone(),
                total: member.size,
                limit: limits.max_member_bytes,
            });
        }
        total = total.saturating_add(member.size);
        if total > limits.max_total_bytes {
            return Err(ArchiveError::TooLarge {
                name: member.name.clone(),
                total,
                limit: limits.max_total_bytes,
            });
        }
        validated.push(member);
    }
    Ok(validated)
}

fn write_all<P: AsRef<Path>>(
    archive_path: P,
    root: &Root,
    limits: Limits,
) -> Result<ExtractReport, ArchiveError> {
    // Re-validate while writing. Doing the checks twice is deliberate: it keeps
    // `extract_file` correct even if the archive is swapped between the two opens,
    // and it removes the "trusted plan" object that a future refactor could pass
    // around unchecked.
    let validated = validate_all(archive_path.as_ref(), root, limits)?;

    let mut report = ExtractReport::default();
    if validated.is_empty() {
        return Ok(report);
    }

    let gzip = detect_gzip(archive_path.as_ref())?;
    let file = fs::File::open(archive_path.as_ref()).map_err(ArchiveError::Io)?;
    if gzip {
        let decoder = flate2::read::GzDecoder::new(file);
        let mut archive = tar::Archive::new(decoder);
        write_members(&mut archive, &validated, &mut report)?;
    } else {
        let mut archive = tar::Archive::new(file);
        write_members(&mut archive, &validated, &mut report)?;
    }
    Ok(report)
}

fn write_members<R: Read>(
    archive: &mut tar::Archive<R>,
    validated: &[ValidatedMember],
    report: &mut ExtractReport,
) -> Result<(), ArchiveError> {
    let entries = archive.entries().map_err(ArchiveError::Io)?;
    for (index, entry) in entries.enumerate() {
        let mut entry = entry.map_err(ArchiveError::Io)?;
        // The validation pass walked the same entries in the same order, so the
        // index lines the two passes up. A shorter second pass cannot happen while
        // the file is unchanged, and the `get` keeps a swap from panicking.
        let Some(member) = validated.get(index) else {
            return Err(ArchiveError::Io(io::Error::new(
                io::ErrorKind::InvalidData,
                "the archive changed between validation and extraction",
            )));
        };

        if member.is_directory {
            fs::create_dir_all(&member.destination).map_err(ArchiveError::Io)?;
            report.directories += 1;
            continue;
        }

        if let Some(parent) = member.destination.parent() {
            fs::create_dir_all(parent).map_err(ArchiveError::Io)?;
        }
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&member.destination)
            .or_else(|error| {
                // Re-extracting over an existing tree is legitimate (an app package
                // upgrade replaces files in place).
                if error.kind() == io::ErrorKind::AlreadyExists {
                    fs::OpenOptions::new()
                        .write(true)
                        .truncate(true)
                        .open(&member.destination)
                } else {
                    Err(error)
                }
            })
            .map_err(ArchiveError::Io)?;

        let mut file = file;
        let copied = io::copy(&mut entry, &mut file).map_err(ArchiveError::Io)?;
        // Drop the handle before chmod: on some filesystems a mode change on an open
        // write handle is either ignored or races the flush.
        drop(file);
        restore_mode(&member.destination, member.mode);
        report.bytes = report.bytes.saturating_add(copied);
        report.files += 1;
    }
    Ok(())
}

/// The mode a member is written with, derived from the archive's own `mode` bits.
///
/// # Why this is a normalisation rather than a copy
///
/// A tar header's `mode` is attacker-controlled data. Restoring it verbatim would
/// let a package ship a world-writable `0o666` file or a `setuid` one, and neither
/// has a legitimate reading for an application package or a backup. What the
/// archive legitimately carries is **one** bit of information the unpacker cannot
/// infer: "this member is a program". So the rule is:
///
/// * any executable bit set (`mode & 0o111`) → `0o755`;
/// * otherwise → `0o644`.
///
/// Without it, every packaged module binary lands as `0644` and the host's
/// `exec` fails with `EACCES` — which is exactly DIFF-055's neighbour defect: the
/// first real `<package>` swap in `04 §2` step 3 could never start
/// (`docs/rust-refactor/lanes/_gates/P1.md` §3.1 defect 6).
#[must_use]
pub fn writable_mode(archive_mode: u32) -> u32 {
    if archive_mode & 0o111 != 0 {
        0o755
    } else {
        0o644
    }
}

/// Applies [`writable_mode`] to a freshly written file.
///
/// A non-unix target keeps the default, since its permission model is not the tar
/// one; the module binaries in an application package are a unix concern only.
fn restore_mode(destination: &Path, archive_mode: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = writable_mode(archive_mode);
        // Best effort: the caller's `Root` already contains the path, and a
        // permission bit is not worth failing an otherwise complete extraction
        // (a read-only filesystem would report EROFS here and the content is
        // already correct). A caller that needs the bits to be exact asserts on
        // the result, as the acceptance test does.
        let _ = fs::set_permissions(destination, fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    {
        let _ = (destination, archive_mode);
    }
}

/// Is the file gzip-compressed? Checks the magic bytes rather than the extension,
/// because `mediatree-app-<ver>.tar.gz` is the contract but a caller may pass a path
/// without a suffix.
fn detect_gzip(path: &Path) -> Result<bool, ArchiveError> {
    use std::io::Read as _;
    let mut file = fs::File::open(path).map_err(ArchiveError::Io)?;
    let mut magic = [0u8; 2];
    file.read_exact(&mut magic).map_err(ArchiveError::Io)?;
    Ok(magic == [0x1f, 0x8b])
}

/// Extract from an already-open archive (uncompressed only).
///
/// Single pass: each member is validated immediately before it is written. That is
/// still **safe against DIFF-055**, because a link member is refused at its own
/// position and a link is never created, so no later member can traverse one. It is
/// *not* atomic: a bomb or a late bad member leaves earlier files behind, which is
/// why the updater uses [`extract_file`].
pub fn extract<R: Read>(
    mut archive: tar::Archive<R>,
    root: &Root,
    limits: Limits,
) -> Result<ExtractReport, ArchiveError> {
    let mut report = ExtractReport::default();
    let mut total: u64 = 0;
    {
        let entries = archive.entries().map_err(ArchiveError::Io)?;
        for (index, entry) in entries.enumerate() {
            let mut entry = entry.map_err(ArchiveError::Io)?;
            if index >= limits.max_members {
                return Err(ArchiveError::TooManyMembers {
                    limit: limits.max_members,
                });
            }
            let member = validate_member(root, &mut entry)?;
            if member.size > limits.max_member_bytes {
                return Err(ArchiveError::TooLarge {
                    name: member.name.clone(),
                    total: member.size,
                    limit: limits.max_member_bytes,
                });
            }
            total = total.saturating_add(member.size);
            if total > limits.max_total_bytes {
                return Err(ArchiveError::TooLarge {
                    name: member.name.clone(),
                    total,
                    limit: limits.max_total_bytes,
                });
            }

            if member.is_directory {
                fs::create_dir_all(&member.destination).map_err(ArchiveError::Io)?;
                report.directories += 1;
                continue;
            }
            if let Some(parent) = member.destination.parent() {
                fs::create_dir_all(parent).map_err(ArchiveError::Io)?;
            }
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&member.destination)
                .or_else(|error| {
                    if error.kind() == io::ErrorKind::AlreadyExists {
                        fs::OpenOptions::new()
                            .write(true)
                            .truncate(true)
                            .open(&member.destination)
                    } else {
                        Err(error)
                    }
                })
                .map_err(ArchiveError::Io)?;
            let copied = io::copy(&mut entry, &mut file).map_err(ArchiveError::Io)?;
            drop(file);
            restore_mode(&member.destination, member.mode);
            report.bytes = report.bytes.saturating_add(copied);
            report.files += 1;
        }
    }
    Ok(report)
}

/// Resolve a member's `linkname` against the root, for error reporting.
///
/// Only used to name the escape in [`ArchiveError::ForbiddenMemberType`]; links are
/// never written. Exposed because the acceptance evidence for DIFF-055 is "the
/// error message shows where the link pointed".
pub fn resolve_link_target(root: &Root, link_name: &Path) -> Option<PathBuf> {
    if link_name.is_absolute() {
        return Some(link_name.to_path_buf());
    }
    // A relative linkname is relative to the member's own directory; without that
    // context the best we can do is resolve it against the root, which is what a
    // reviewer reading the error needs.
    let joined = root.as_path().join(link_name);
    Some(joined)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    struct TempRoot {
        dir: tempfile::TempDir,
        root: Root,
    }

    impl TempRoot {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = Root::new(dir.path()).unwrap();
            Self { dir, root }
        }
    }

    fn build_archive(builder: impl FnOnce(&mut tar::Builder<Vec<u8>>)) -> Vec<u8> {
        let mut archive = tar::Builder::new(Vec::new());
        builder(&mut archive);
        // `finish` writes the two zero blocks that mark the end of the archive.
        // `into_inner` alone leaves an archive a reader can refuse to complete.
        archive.finish().unwrap();
        archive.into_inner().unwrap()
    }

    /// Hand-rolled tar, because `tar-rs` refuses to *build* an archive whose
    /// member names contain `..` or are empty - and an attacker is not using
    /// `tar-rs`. Writing the 512-byte header directly is the only way to test the
    /// shapes this module must reject.
    struct RawMember<'a> {
        name: &'a [u8],
        entry_type: u8,
        link_name: &'a [u8],
        data: &'a [u8],
    }

    fn raw_tar(members: &[RawMember<'_>]) -> Vec<u8> {
        let mut out = Vec::new();
        for member in members {
            let mut header = [0u8; 512];
            header[..member.name.len()].copy_from_slice(member.name);
            header[100..108].copy_from_slice(b"0000644\0");
            header[108..116].copy_from_slice(b"0000000\0");
            header[116..124].copy_from_slice(b"0000000\0");
            // size is octal in bytes 124..136
            let size = format!("{:011o}\0", member.data.len());
            header[124..136].copy_from_slice(size.as_bytes());
            header[136..148].copy_from_slice(b"00000000000\0");
            // Checksum field is spaces while computing.
            header[148..156].copy_from_slice(b"        ");
            header[156] = member.entry_type;
            header[157..157 + member.link_name.len()].copy_from_slice(member.link_name);
            let checksum: u32 = header.iter().map(|byte| u32::from(*byte)).sum();
            header[148..156].copy_from_slice(format!("{checksum:06o}\0 ").as_bytes());
            out.extend_from_slice(&header);
            out.extend_from_slice(member.data);
            let padding = (512 - (member.data.len() % 512)) % 512;
            out.extend(std::iter::repeat_n(0u8, padding));
        }
        out.extend(std::iter::repeat_n(0u8, 1024));
        out
    }

    fn append_file(archive: &mut tar::Builder<Vec<u8>>, name: &str, contents: &[u8]) {
        append_file_with_mode(archive, name, contents, 0o644);
    }

    fn append_file_with_mode(
        archive: &mut tar::Builder<Vec<u8>>,
        name: &str,
        contents: &[u8],
        mode: u32,
    ) {
        let mut header = tar::Header::new_gnu();
        header.set_size(contents.len() as u64);
        header.set_mode(mode);
        header.set_cksum();
        archive.append_data(&mut header, name, contents).unwrap();
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn append_symlink(archive: &mut tar::Builder<Vec<u8>>, name: &str, target: &str) {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        header.set_mode(0o777);
        header.set_cksum();
        archive.append_link(&mut header, name, target).unwrap();
    }

    #[test]
    fn a_plain_tree_extracts() {
        let temp = TempRoot::new();
        let bytes = build_archive(|archive| {
            append_file(archive, "VERSION", b"1.0.0");
            append_file(archive, "bin/mt-host", b"#!/bin/sh\n");
        });
        let archive = tar::Archive::new(Cursor::new(bytes));
        let report = extract(archive, &temp.root, Limits::default()).unwrap();
        assert_eq!(report.files, 2);
        assert_eq!(fs::read(temp.dir.path().join("VERSION")).unwrap(), b"1.0.0");
        assert!(temp.dir.path().join("bin/mt-host").exists());
    }

    #[test]
    fn parent_escape_and_absolute_paths_are_refused() {
        let temp = TempRoot::new();
        for member in ["../escaped.txt", "/etc/escaped.txt", "a/../../escaped.txt"] {
            let bytes = raw_tar(&[RawMember {
                name: member.as_bytes(),
                entry_type: b'0',
                link_name: b"",
                data: b"x",
            }]);
            let archive = tar::Archive::new(Cursor::new(bytes));
            let error = extract(archive, &temp.root, Limits::default()).unwrap_err();
            assert!(
                matches!(
                    error,
                    ArchiveError::PathEscape { .. } | ArchiveError::SymlinkEscape { .. }
                ),
                "{member:?} gave {error:?}"
            );
            // Nothing was written anywhere.
            assert_eq!(fs::read_dir(temp.dir.path()).unwrap().count(), 0);
        }
    }

    /// The DIFF-055 shape, end to end.
    #[test]
    fn symlink_traversal_is_refused() {
        let temp = TempRoot::new();
        let outside = tempfile::tempdir().unwrap();
        let outside_path = outside.path().canonicalize().unwrap();

        let bytes = build_archive(|archive| {
            append_symlink(archive, "link", outside_path.to_str().unwrap());
            append_file(archive, "link/escaped.txt", b"ESCAPED!");
        });

        let archive = tar::Archive::new(Cursor::new(bytes));
        let error = extract(archive, &temp.root, Limits::default()).unwrap_err();
        match &error {
            ArchiveError::ForbiddenMemberType { name, kind, target } => {
                assert_eq!(name, "link");
                assert_eq!(*kind, "symlink");
                // The linkname is validated and reported - the step
                // `_safe_extract_tar` was missing.
                assert_eq!(target.as_deref(), Some(outside_path.as_path()));
            }
            other => panic!("expected a forbidden member type, got {other:?}"),
        }

        // And, the point of the whole exercise: nothing landed outside.
        assert!(
            !outside_path.join("escaped.txt").exists(),
            "symlink traversal wrote outside the target directory"
        );
        // Nothing landed inside either: validation happened before any write.
        assert_eq!(fs::read_dir(temp.dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn hardlinks_and_devices_are_refused() {
        let temp = TempRoot::new();
        // Hardlink member.
        let bytes = build_archive(|archive| {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Link);
            header.set_size(0);
            header.set_mode(0o644);
            header.set_cksum();
            archive
                .append_link(&mut header, "hard", "/etc/passwd")
                .unwrap();
        });
        let archive = tar::Archive::new(Cursor::new(bytes));
        let error = extract(archive, &temp.root, Limits::default()).unwrap_err();
        assert!(matches!(
            error,
            ArchiveError::ForbiddenMemberType {
                kind: "hardlink",
                ..
            }
        ));

        // Character device member.
        let bytes = build_archive(|archive| {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Char);
            header.set_size(0);
            header.set_device_major(1).unwrap();
            header.set_device_minor(3).unwrap();
            header.set_mode(0o666);
            header.set_cksum();
            archive
                .append_data(&mut header, "dev/null", io::empty())
                .unwrap();
        });
        let archive = tar::Archive::new(Cursor::new(bytes));
        let error = extract(archive, &temp.root, Limits::default()).unwrap_err();
        assert!(matches!(
            error,
            ArchiveError::ForbiddenMemberType {
                kind: "character-device",
                ..
            }
        ));
    }

    #[test]
    fn too_many_members_is_refused_before_writing() {
        // Uses `extract_file`, the atomic path: the whole archive is validated before
        // the first byte lands. Streaming `extract` cannot promise that (it validates
        // one member at a time) and documents the difference.
        let temp = TempRoot::new();
        let bytes = build_archive(|archive| {
            for index in 0..5 {
                append_file(archive, &format!("f{index}"), b"x");
            }
        });
        let archive_path = temp.dir.path().join("many.tar");
        fs::write(&archive_path, &bytes).unwrap();
        let output_dir = temp.dir.path().join("out");
        fs::create_dir_all(&output_dir).unwrap();
        let out_root = Root::new(&output_dir).unwrap();

        let limits = Limits {
            max_members: 3,
            ..Limits::default()
        };
        let error = extract_file(&archive_path, &out_root, limits).unwrap_err();
        assert!(matches!(error, ArchiveError::TooManyMembers { limit: 3 }));
        assert_eq!(fs::read_dir(&output_dir).unwrap().count(), 0);
    }

    #[test]
    fn oversized_archive_is_refused_before_writing() {
        // DIFF-066's compression bomb: the declared sizes are checked, so the
        // expansion never happens.
        let temp = TempRoot::new();
        let payload = vec![0u8; 4096];
        let bytes = build_archive(|archive| {
            for index in 0..4 {
                append_file(archive, &format!("bomb{index}"), &payload);
            }
        });
        let limits = Limits {
            max_total_bytes: 4096,
            ..Limits::default()
        };
        let archive_path = temp.dir.path().join("bomb.tar");
        fs::write(&archive_path, &bytes).unwrap();
        let output_dir = temp.dir.path().join("out");
        fs::create_dir_all(&output_dir).unwrap();
        let out_root = Root::new(&output_dir).unwrap();

        let error = extract_file(&archive_path, &out_root, limits).unwrap_err();
        match error {
            ArchiveError::TooLarge { limit, .. } => assert_eq!(limit, 4096),
            other => panic!("expected TooLarge, got {other:?}"),
        }
        assert_eq!(fs::read_dir(&output_dir).unwrap().count(), 0);
    }

    #[test]
    fn a_single_oversized_member_is_refused() {
        let temp = TempRoot::new();
        let bytes = build_archive(|archive| append_file(archive, "big", &vec![0u8; 1024]));
        let limits = Limits {
            max_member_bytes: 512,
            ..Limits::default()
        };
        let archive = tar::Archive::new(Cursor::new(bytes));
        assert!(matches!(
            extract(archive, &temp.root, limits).unwrap_err(),
            ArchiveError::TooLarge { .. }
        ));
    }

    #[test]
    fn a_symlinked_directory_inside_the_root_is_refused() {
        // Even without a link *member*, a pre-existing symlink inside the root must
        // not be traversed (this is the "updater staging directory was tampered
        // with" case).
        let temp = TempRoot::new();
        let outside = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.path(), temp.dir.path().join("evil")).unwrap();

        let bytes = build_archive(|archive| append_file(archive, "evil/pwned.txt", b"pwned"));
        let archive = tar::Archive::new(Cursor::new(bytes));
        let error = extract(archive, &temp.root, Limits::default()).unwrap_err();
        assert!(
            matches!(error, ArchiveError::SymlinkEscape { .. }),
            "got {error:?}"
        );
        assert!(!outside.path().join("pwned.txt").exists());
    }

    #[test]
    fn re_extracting_over_an_existing_tree_truncates() {
        let temp = TempRoot::new();
        fs::write(temp.dir.path().join("VERSION"), b"old-and-long").unwrap();
        let bytes = build_archive(|archive| append_file(archive, "VERSION", b"new"));
        let archive = tar::Archive::new(Cursor::new(bytes));
        extract(archive, &temp.root, Limits::default()).unwrap();
        assert_eq!(fs::read(temp.dir.path().join("VERSION")).unwrap(), b"new");
    }

    #[test]
    fn empty_member_name_is_refused() {
        let temp = TempRoot::new();
        let bytes = raw_tar(&[RawMember {
            name: b"",
            entry_type: b'0',
            link_name: b"",
            data: b"x",
        }]);
        let archive = tar::Archive::new(Cursor::new(bytes));
        let error = extract(archive, &temp.root, Limits::default()).unwrap_err();
        assert!(
            matches!(error, ArchiveError::PathEscape { .. }),
            "got {error:?}"
        );
    }

    /// The mapping is the whole contract: one executable bit means "this is a
    /// program", everything else is data.
    #[test]
    fn writable_mode_keeps_the_executable_bit_and_nothing_else() {
        for executable in [0o755u32, 0o750, 0o555, 0o111, 0o700] {
            assert_eq!(writable_mode(executable), 0o755, "{executable:o}");
        }
        for plain in [0o644u32, 0o600, 0o444, 0o400, 0] {
            assert_eq!(writable_mode(plain), 0o644, "{plain:o}");
        }
        // Never world-writable, never setuid, whatever the header claimed.
        assert_eq!(writable_mode(0o777), 0o755);
        assert_eq!(writable_mode(0o4755), 0o755);
        assert_eq!(writable_mode(0o666), 0o644);
    }

    /// **The P1 defect**: a packaged module binary must come out executable.
    ///
    /// `04 §2` step 3 spawns `bin/mod-catalog` straight out of the staging
    /// directory. Writing it `0644` made every first swap of a real package fail
    /// with `EACCES` — which reads as "the engine cannot start modules".
    #[cfg(unix)]
    #[test]
    fn extraction_restores_the_executable_bit() {
        let temp = TempRoot::new();
        let bytes = build_archive(|archive| {
            append_file_with_mode(archive, "bin/mod-catalog", b"\x7fELF", 0o755);
            append_file_with_mode(archive, "module.json", b"{}", 0o644);
            append_file_with_mode(archive, "bin/nested/helper", b"#!/bin/sh\n", 0o750);
        });
        let archive_path = temp.dir.path().join("pkg.tar");
        fs::write(&archive_path, &bytes).unwrap();
        let output_dir = temp.dir.path().join("out");
        fs::create_dir_all(&output_dir).unwrap();
        let out_root = Root::new(&output_dir).unwrap();

        let report = extract_file(&archive_path, &out_root, Limits::default()).unwrap();
        assert_eq!(report.files, 3);
        assert_eq!(mode_of(&output_dir.join("bin/mod-catalog")), 0o755);
        assert_eq!(mode_of(&output_dir.join("module.json")), 0o644);
        assert_eq!(mode_of(&output_dir.join("bin/nested/helper")), 0o755);
    }

    /// The streaming path (`extract`) restores the bit too, not just `extract_file`.
    #[cfg(unix)]
    #[test]
    fn streaming_extraction_restores_the_executable_bit() {
        let temp = TempRoot::new();
        let bytes = build_archive(|archive| {
            append_file_with_mode(archive, "bin/mt-host", b"#!/bin/sh\n", 0o755);
        });
        let archive = tar::Archive::new(Cursor::new(bytes));
        extract(archive, &temp.root, Limits::default()).unwrap();
        assert_eq!(mode_of(&temp.dir.path().join("bin/mt-host")), 0o755);
    }

    /// Overwriting an existing tree (an in-place upgrade) re-applies the mode, so a
    /// previously non-executable file is fixed by the upgrade.
    #[cfg(unix)]
    #[test]
    fn re_extraction_applies_the_mode_to_an_existing_file() {
        let temp = TempRoot::new();
        let target = temp.dir.path().join("bin/mod-catalog");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, b"old").unwrap();
        // The file a first (buggy) extraction would have left behind.
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();

        let bytes = build_archive(|archive| {
            append_file_with_mode(archive, "bin/mod-catalog", b"new", 0o755);
        });
        let archive = tar::Archive::new(Cursor::new(bytes));
        extract(archive, &temp.root, Limits::default()).unwrap();
        assert_eq!(mode_of(&target), 0o755);
        assert_eq!(fs::read(&target).unwrap(), b"new");
    }
}
