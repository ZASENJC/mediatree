//! `admin.snapshot`, `admin.restore` and the limits for an uploaded archive.

use serde::{Deserialize, Serialize};

use crate::error::{ErrorCode, StoragedError};

/// `admin.snapshot`: one database file with every committed change, including those still
/// in the write-ahead log (DIFF-002).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotRequest {
    /// A `.db`, `.sqlite`, `.sqlite3` or `.tmp` file inside `<data_dir>/backups`,
    /// absolute or relative to the data directory. Missing directories are created.
    pub dest: String,
    /// Replace an existing file.
    #[serde(default)]
    pub overwrite: bool,
}

/// The result of `admin.snapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotReport {
    /// The snapshot file, as an absolute path.
    pub path: String,
    /// Size in bytes.
    pub bytes: u64,
    /// Size in pages.
    pub pages: u64,
    /// Bytes per page.
    pub page_size: u64,
    /// Always `ok`; a damaged copy is an error.
    pub integrity_check: String,
    /// Rows in the snapshot.
    pub counts: CountSummary,
}

/// Row counts of a snapshot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CountSummary {
    /// `movies` rows.
    pub movies: u64,
    /// `categories` rows.
    pub categories: u64,
    /// `user_data` rows.
    pub user_data: u64,
    /// `tags` rows.
    pub tags: u64,
}

/// `admin.restore`: replaces the live database with a verified copy of `src`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreRequest {
    /// A database file inside the data directory, without a journal beside it.
    pub src: String,
    /// Keep the replaced database as `browser.db.pre-restore`. A damaged one is always
    /// kept, elsewhere: see [`RestoreReport::damaged_path`].
    #[serde(default = "default_true")]
    pub keep_backup: bool,
}

fn default_true() -> bool {
    true
}

/// What the name of a kept damaged database continues with after `browser.db`; a local time
/// follows. The directory appears in one step, which is when that restore is complete.
pub const DAMAGED_SUFFIX: &str = ".damaged-";

/// The result of a successful `admin.restore`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreReport {
    /// The live database.
    pub path: String,
    /// What the accepted file contained.
    pub verify: VerifyReport,
    /// Size of the restored database in bytes.
    pub bytes: u64,
    /// The replaced database, with `keep_backup`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_path: Option<String>,
    /// Set when the replaced database was damaged: the new directory with its files as they
    /// were, named after [`DAMAGED_SUFFIX`]. `browser.db.pre-restore` is untouched then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub damaged_path: Option<String>,
    /// Rows that name a movie the restored database does not have; they are kept
    /// (CCR-007). `None` means that the sender did not count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orphan_count: Option<u64>,
}

/// What `admin.restore` found in the file before it migrated its copy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyReport {
    /// Always `ok`; anything else is a rejection.
    pub integrity_check: String,
    /// Tables in the file.
    pub tables: Vec<String>,
    /// Tables that an older version did not have yet; the migration added them.
    #[serde(default)]
    pub absent_tables: Vec<String>,
    /// Bytes per page.
    pub page_size: u64,
}

/// One member of an uploaded archive, as listed before anything is unpacked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveMember {
    /// Name in the archive, with forward slashes.
    pub name: String,
    /// Declared uncompressed size in bytes.
    pub size: u64,
    /// Whether it is a regular file rather than a directory, link or device.
    pub is_file: bool,
}

/// Limits an uploaded archive has to meet before unpacking (DIFF-066).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnpackLimits {
    /// Total uncompressed size of all members, in bytes.
    pub max_total_bytes: u64,
    /// Number of members.
    pub max_members: u64,
}

impl UnpackLimits {
    /// 2 GiB.
    pub const DEFAULT_MAX_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;

    /// 100,000 members.
    pub const DEFAULT_MAX_MEMBERS: u64 = 100_000;

    /// The shipped limits.
    pub const DEFAULT: UnpackLimits = UnpackLimits {
        max_total_bytes: UnpackLimits::DEFAULT_MAX_TOTAL_BYTES,
        max_members: UnpackLimits::DEFAULT_MAX_MEMBERS,
    };

    /// Returns the total declared size.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::ArchiveMemberRejected`] for a link, device or escaping name,
    /// [`ErrorCode::ArchiveTooLarge`] for too many members or bytes.
    pub fn check(&self, members: &[ArchiveMember]) -> Result<u64, StoragedError> {
        let too_large = |message: String| StoragedError::new(ErrorCode::ArchiveTooLarge, message);
        let rejected =
            |message: String| StoragedError::new(ErrorCode::ArchiveMemberRejected, message);
        if members.len() as u64 > self.max_members {
            return Err(too_large(format!(
                "archive declares {} members, the limit is {}",
                members.len(),
                self.max_members
            )));
        }
        let mut total: u64 = 0;
        for ArchiveMember {
            name,
            size,
            is_file,
        } in members
        {
            if !is_file {
                return Err(rejected(format!(
                    "archive member `{name}` is not a regular file"
                )));
            }
            if name.starts_with('/') || name.split('/').any(|part| part == "..") {
                return Err(rejected(format!(
                    "archive member `{name}` escapes the archive root"
                )));
            }
            total = total.saturating_add(*size);
            if total > self.max_total_bytes {
                return Err(too_large(format!(
                    "archive declares {total} bytes at member `{name}` ({size} bytes), \
                     the limit is {}",
                    self.max_total_bytes
                )));
            }
        }
        Ok(total)
    }
}

impl Default for UnpackLimits {
    fn default() -> Self {
        UnpackLimits::DEFAULT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, size: u64) -> ArchiveMember {
        ArchiveMember {
            name: name.to_owned(),
            size,
            is_file: true,
        }
    }

    fn refusal(limits: UnpackLimits, members: &[ArchiveMember]) -> (ErrorCode, String) {
        let error = limits.check(members).unwrap_err();
        (error.code, error.message)
    }

    #[test]
    fn a_real_backup_passes() {
        let members = [
            file("browser.db", 593_920),
            file("covers/a..b.jpg", 200_000),
        ];
        assert_eq!(UnpackLimits::DEFAULT.check(&members).unwrap(), 793_920);
    }

    #[test]
    fn a_bomb_is_refused_by_its_declared_size() {
        let limits = UnpackLimits {
            max_total_bytes: 1_048_576,
            max_members: 2,
        };
        let bomb = [file("covers/bomb.bin", 52_428_800), file("browser.db", 100)];
        let (code, message) = refusal(limits, &bomb);
        assert_eq!(code, ErrorCode::ArchiveTooLarge);
        assert!(message.contains("52428800"), "{message}");
        let many = [file("a", 1), file("b", 1), file("c", 1)];
        assert_eq!(refusal(limits, &many).0, ErrorCode::ArchiveTooLarge);
        let wrapping = [file("a", 1), file("b", u64::MAX)];
        assert_eq!(
            refusal(UnpackLimits::DEFAULT, &wrapping).0,
            ErrorCode::ArchiveTooLarge
        );
    }

    #[test]
    fn links_and_escaping_names_are_refused() {
        let link = ArchiveMember {
            is_file: false,
            ..file("link", 0)
        };
        for member in [
            link,
            file("../a", 1),
            file("/etc/a", 1),
            file("a/../../b", 1),
        ] {
            let (code, _) = refusal(UnpackLimits::DEFAULT, &[member]);
            assert_eq!(code, ErrorCode::ArchiveMemberRejected);
        }
    }

    #[test]
    fn an_older_report_lacks_the_later_fields() {
        let report = r#"{"path":"/d/browser.db","bytes":1,
            "verify":{"integrity_check":"ok","tables":["movies"],"page_size":4096}}"#;
        let report: RestoreReport = serde_json::from_str(report).unwrap();
        assert_eq!((report.orphan_count, report.damaged_path), (None, None));
    }
}
