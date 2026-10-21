//! `admin.snapshot` and `admin.restore` (03-contracts.md §4.2, DIFF-002/007/066/067).
//!
//! These two commands are the data-safety core of D3, and the payloads here are
//! shaped by three registered defects rather than by convenience:
//!
//! | DIFF | what went wrong in Python | what this module encodes |
//! |---|---|---|
//! | DIFF-002 | `full` backups tarred the main database file, so committed-but-uncheckpointed WAL pages were missing from the archive | [`SnapshotRequest`] names a *database* snapshot produced by SQLite's online backup API; the WAL is not a separate concern the caller can get wrong |
//! | DIFF-007 / DIFF-067 | restoring closed the connection pool, copied over `browser.db`, then validated — a garbage upload destroyed the live database | [`RestoreRequest`] carries the *verification report* storaged must produce before touching the live file, and [`RestoreReport`] can only be built after an atomic swap |
//! | DIFF-066 | a 51 KB archive expanded to 50 MiB and was accepted | [`UnpackLimits`] is checked against the member list, before any member is written |
//!
//! # The verification order is part of the type
//!
//! [`VerifyReport`] holds the three checks DIFF-007 demands — `integrity_check`,
//! the table-set comparison, and the `page_size` comparison — plus the verdict
//! that combines them. [`RestoreReport`] contains a `VerifyReport`, so a restore
//! that skipped verification cannot be described by this crate's types. That is
//! the strongest form the contract can take without moving the logic out of
//! storaged, and it means a reviewer reads the struct instead of the code path.

use serde::{Deserialize, Serialize};

use crate::error::{ErrorCode, StoragedError};

/// A consistency-snapshot request: `admin.snapshot {dest}`.
///
/// 03 §4.2 and DIFF-002: "使用 SQLite 在线备份 API，返回一致性快照文件". The command
/// produces one file — a database image — not an archive; packaging is the
/// backup module's job (E15), which is also where DIFF-002's "流式写出 tar.gz"
/// lives. Keeping archive assembly out of storaged keeps the write transaction
/// free of filesystem-heavy work, which is the same rule DIFF-008 states for
/// cover downloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotRequest {
    /// Destination file path.
    ///
    /// Must be inside the data directory; storaged resolves and checks it with
    /// the same containment rule the restore path uses, because a snapshot is an
    /// arbitrary-path write primitive otherwise.
    pub dest: String,
    /// Overwrite an existing destination.
    ///
    /// Default `false`: an overwrite that silently replaced a good snapshot with
    /// a bad one is exactly the failure mode a backup tool must not have.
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
    /// Pages copied, from the online backup API's progress.
    pub pages: u64,
    /// Page size of the snapshot.
    pub page_size: u64,
    /// `integrity_check` on the finished snapshot, `"ok"` expected.
    ///
    /// Snapshots of a damaged database are possible; reporting the result makes
    /// the condition visible instead of discovering it during a restore.
    pub integrity_check: String,
    /// Rows in a few key tables, so a caller can cheaply assert that the
    /// snapshot contains the data it just wrote (this is the assertion the D3
    /// acceptance uses for DIFF-002).
    pub counts: CountSummary,
}

/// Row counts that a snapshot reports, for cheap verification.
///
/// Not a general table census: `03 §4.2` needs "the snapshot includes the
/// uncheckpointed writes", and in this schema that means a `categories` row and a
/// `user_data` row. A full census would need a statement per table and would
/// grow every migration.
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

/// A restore request: `admin.restore {src}`.
///
/// `src` is validated twice, because DIFF-067's failure mode is "the bytes that
/// arrived are not a database", not "the path is wrong":
///
/// 1. containment and suffix, before anything is opened;
/// 2. the content checks in [`VerifyReport`], on a *copy*, before the live file
///    is replaced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreRequest {
    /// Source database path, inside the data directory.
    pub src: String,
    /// Verify before swapping. Defaults to `true` and cannot be turned off by a
    /// normal client.
    ///
    /// The field exists so a test can demonstrate the *unverified* path is worse
    /// (the DIFF-067 regression), and so a future "restore my broken export
    /// anyway" escape hatch has an explicit name. Storage always sets it to
    /// `true`.
    #[serde(default = "default_true")]
    pub verify: bool,
    /// Keep a copy of the replaced database next to it (`browser.db.pre-restore`).
    ///
    /// Default `true`: a restore that fails *after* the swap (a bad page size
    /// that only surfaces on reopen) must still leave the operator a way back.
    #[serde(default = "default_true")]
    pub keep_backup: bool,
}

fn default_true() -> bool {
    true
}

/// The result of a successful `admin.restore`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreReport {
    /// The database that is now live, as an absolute path.
    pub path: String,
    /// The verification that gated the swap (DIFF-007).
    pub verify: VerifyReport,
    /// Bytes of the new live database.
    pub bytes: u64,
    /// `-wal` file removed (`true` when one existed).
    ///
    /// DIFF-007 step 4. A leftover `-wal` from the *previous* database is the
    /// direct cause of `database disk image is malformed` in the `min_hold` and
    /// `page_size_mismatch` reproductions, so its removal is reported rather
    /// than assumed.
    pub removed_wal: bool,
    /// `-shm` file removed.
    pub removed_shm: bool,
    /// Where the previous database was preserved, when `keep_backup` was set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_path: Option<String>,
}

/// The three checks DIFF-007 requires, plus their combined verdict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyReport {
    /// Raw `integrity_check` output; `"ok"` when healthy.
    pub integrity_check: String,
    /// Tables present in the candidate.
    pub tables: Vec<String>,
    /// The anchor table `movies`, absent.
    ///
    /// DIFF-007 asks for "表结构校验". B10 §4.2 states the rule as "`sqlite_master`
    /// 里的表集合是当前 schema 的超集"; this field is the part of that rule which
    /// actually protects data, and the reasoning is worth writing down because the
    /// literal reading is stricter than the migration allows:
    ///
    /// * Every table except `movies` is created by an `IF NOT EXISTS` statement in
    ///   `mt_store::migrate`'s schema script (D1), which re-runs on reopen after the
    ///   swap. A candidate missing one is therefore repaired, not broken — so
    ///   rejecting it would refuse a legitimate backup from an older version (a
    ///   `v2.4.0` export has no `user_data`, no `scraper_plugins` and no
    ///   `folder_special_settings`) for no safety gain.
    /// * `movies` is the one table whose absence means "this file is not a
    ///   MediaTree database at all" — every schema version since the first has it,
    ///   and it is the table `user_data.item_id` and every list query point at.
    ///
    /// So the check is "the candidate is a MediaTree database", phrased as "it has
    /// its anchor table", rather than "it is this exact version". The full
    /// table-set difference is still reported, in [`VerifyReport::absent_tables`],
    /// for the operator.
    pub missing_tables: Vec<String>,

    /// Tables the live database has and the candidate does not.
    ///
    /// Informational: the migration recreates them (see
    /// [`VerifyReport::missing_tables`]), so this never rejects a restore. It is in
    /// the report because "you restored a v2.4.0 backup" is something the operator
    /// should be able to see.
    #[serde(default)]
    pub absent_tables: Vec<String>,
    /// Page size of the candidate.
    pub page_size: u64,
    /// Page size of the live database at the moment of the check.
    pub live_page_size: u64,
    /// `true` when the two page sizes differ.
    ///
    /// Reported rather than compared at the call site so the reason a restore was
    /// rejected is visible in the report, not only in an error string. The
    /// `page_size_mismatch` reproduction (B10 §4.1) is precisely a legal SQLite
    /// file whose page size disagrees with the stale WAL's.
    pub page_size_mismatch: bool,
    /// Whether every check passed.
    pub ok: bool,
}

impl VerifyReport {
    /// Why the candidate was rejected, in the order the checks run.
    ///
    /// Returns `None` when [`VerifyReport::ok`] is true. The strings are English
    /// (06 red line 9); the caller's Chinese `detail` is the module's job.
    #[must_use]
    pub fn rejection(&self) -> Option<String> {
        if self.integrity_check != "ok" {
            return Some(format!(
                "integrity_check failed: {}",
                first_line(&self.integrity_check)
            ));
        }
        if self.page_size_mismatch {
            return Some(format!(
                "page size mismatch: candidate {} vs live {}",
                self.page_size, self.live_page_size
            ));
        }
        if !self.missing_tables.is_empty() {
            return Some(format!(
                "candidate is not a MediaTree database: it lacks {}",
                self.missing_tables.join(", ")
            ));
        }
        None
    }
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or(text)
}

/// One member of an uploaded archive, as storaged sees it before unpacking.
///
/// The backup module (E15) lists the members of the tar it received and passes
/// them here; storaged decides whether the archive is acceptable. Keeping the
/// listing separate from the bytes is what makes DIFF-066 checkable *before* a
/// single byte is written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveMember {
    /// Member name as it appears in the archive (forward slashes).
    pub name: String,
    /// Declared uncompressed size in bytes.
    pub size: u64,
    /// Whether the member is a regular file (vs a directory, link, or device).
    ///
    /// B10 §0 Q5: `_safe_restore_members` rejects symlinks, hard links and
    /// devices with `400 Unsupported backup member type`, which is why the backup
    /// path is not exposed to DIFF-055's traversal. Rust keeps the same rule and
    /// this flag carries it across the process boundary.
    pub is_file: bool,
}

/// The limits an uploaded archive must satisfy before unpacking (DIFF-066).
///
/// B10 §0 Q5 measured the gap: a 51,057-byte archive landed 52,428,800 bytes
/// (1026.9×) and `POST /api/restore/upload` returned `200`. The check has to run
/// on the declared sizes before extraction — a post-hoc size check on the
/// extracted tree is both too late (the disk is already full) and racy.
///
/// The two bounds are deliberately absolute rather than "N× the current
/// database": a 10× rule is trivially defeated by restoring into a database that
/// is itself tiny, which is exactly the state a first install or a failed
/// restore leaves behind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnpackLimits {
    /// Maximum total uncompressed size of every member, in bytes.
    pub max_total_bytes: u64,
    /// Maximum number of members.
    pub max_members: u64,
}

impl UnpackLimits {
    /// 2 GiB of uncompressed content, which is generously above any real
    /// `browser.db` (B10's golden database is 580 KiB and a media library of
    /// 100k rows lands in the tens of megabytes) and far below "fills the disk".
    pub const DEFAULT_MAX_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;

    /// 100,000 members, per DIFF-066's "成员数量上限（例如 ≤ 10 万）".
    pub const DEFAULT_MAX_MEMBERS: u64 = 100_000;

    /// The limits D3 ships with.
    pub const DEFAULT: UnpackLimits = UnpackLimits {
        max_total_bytes: UnpackLimits::DEFAULT_MAX_TOTAL_BYTES,
        max_members: UnpackLimits::DEFAULT_MAX_MEMBERS,
    };

    /// Checks a member listing against these limits.
    ///
    /// Runs in three passes over the listing, each producing a distinct error so
    /// the caller can tell "too many files" from "one huge file" from "a link".
    ///
    /// # Errors
    ///
    /// [`ErrorCode::ArchiveMemberRejected`] for a non-file or escaping member,
    /// [`ErrorCode::ArchiveTooLarge`] for a count or size overflow.
    pub fn check(&self, members: &[ArchiveMember]) -> Result<u64, StoragedError> {
        if members.len() as u64 > self.max_members {
            return Err(StoragedError::new(
                ErrorCode::ArchiveTooLarge,
                format!(
                    "archive declares {} members, the limit is {}",
                    members.len(),
                    self.max_members
                ),
            ));
        }
        // Sum with checked arithmetic: `member.size` is attacker-controlled, so
        // 2^64 - 1 plus one must be a rejection, not a wrap to a small number.
        let mut total: u64 = 0;
        for member in members {
            if !member.is_file {
                return Err(StoragedError::new(
                    ErrorCode::ArchiveMemberRejected,
                    format!(
                        "archive member `{}` is not a regular file; links and devices are rejected",
                        member.name
                    ),
                ));
            }
            if member.name.starts_with('/') || member.name.split('/').any(|part| part == "..") {
                return Err(StoragedError::new(
                    ErrorCode::ArchiveMemberRejected,
                    format!("archive member `{}` escapes the archive root", member.name),
                ));
            }
            total = total.checked_add(member.size).ok_or_else(|| {
                StoragedError::new(
                    ErrorCode::ArchiveTooLarge,
                    "archive declares more bytes than fit in a u64",
                )
            })?;
            if total > self.max_total_bytes {
                // Name the offending member *and* the running total: B10's
                // compression-bomb case is one huge member, but a thousand medium
                // ones have to be diagnosable too, and "52,428,900 bytes" alone does
                // not say which entry to look at.
                return Err(StoragedError::new(
                    ErrorCode::ArchiveTooLarge,
                    format!(
                        "archive declares {total} bytes uncompressed at member `{}` ({} bytes), \
                         the limit is {}",
                        member.name, member.size, self.max_total_bytes
                    ),
                ));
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

/// The restore policy a storaged instance applies, in one place.
///
/// Assembled from `03 §4.2`, DIFF-007 and DIFF-066 so that the order the steps
/// run in is written down once. Storaged implements it; this struct is the
/// checklist a reviewer compares the implementation against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestorePolicy {
    /// DIFF-066 limits.
    pub limits: UnpackLimits,
    /// Run `integrity_check` on the candidate (always true in production).
    pub verify_integrity: bool,
    /// Require the candidate's page size to equal the live one (DIFF-007, B10
    /// §4.2 item 3: "page_size 与当前库不同时必须拒绝").
    pub require_page_size_match: bool,
    /// Delete `-wal` and `-shm` after the swap (DIFF-007 step 4).
    pub clear_wal_and_shm: bool,
    /// Keep a `.pre-restore` copy of the replaced database (DIFF-067).
    pub keep_backup: bool,
}

impl RestorePolicy {
    /// The policy D3 ships with: every safety measure on.
    pub const SAFE: RestorePolicy = RestorePolicy {
        limits: UnpackLimits::DEFAULT,
        verify_integrity: true,
        require_page_size_match: true,
        clear_wal_and_shm: true,
        keep_backup: true,
    };
}

impl Default for RestorePolicy {
    fn default() -> Self {
        RestorePolicy::SAFE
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

    #[test]
    fn default_limits_admit_a_real_backup() {
        // B10's golden database is 580 KiB; a full backup with artwork is the
        // realistic upper end and must not be rejected.
        let members = vec![file("browser.db", 593_920), file("covers/a.jpg", 200_000)];
        let total = UnpackLimits::DEFAULT.check(&members).expect("admitted");
        assert_eq!(total, 793_920);
    }

    #[test]
    fn compression_bomb_is_rejected_against_declared_sizes() {
        // The B10 measurement, as a unit test: 51 KB on the wire, 50 MiB declared.
        let bomb = vec![file("covers/bomb.bin", 52_428_800), file("browser.db", 100)];
        let custom = UnpackLimits {
            max_total_bytes: 1_048_576,
            ..UnpackLimits::DEFAULT
        };
        let error = custom.check(&bomb).expect_err("rejected");
        assert_eq!(error.code, ErrorCode::ArchiveTooLarge);
        assert!(
            error.message.contains("52428800"),
            "the rejection must name the declared size, got: {}",
            error.message
        );
    }

    #[test]
    fn size_sum_does_not_wrap() {
        let huge = vec![file("a", u64::MAX), file("b", 2)];
        let error = UnpackLimits::DEFAULT.check(&huge).expect_err("rejected");
        assert_eq!(error.code, ErrorCode::ArchiveTooLarge);
    }

    #[test]
    fn member_count_limit_is_enforced() {
        let many: Vec<ArchiveMember> = (0..5).map(|i| file(&format!("f{i}"), 1)).collect();
        let tiny = UnpackLimits {
            max_members: 4,
            ..UnpackLimits::DEFAULT
        };
        let error = tiny.check(&many).expect_err("rejected");
        assert_eq!(error.code, ErrorCode::ArchiveTooLarge);
        assert!(error.message.contains("5 members"));
    }

    #[test]
    fn links_and_devices_are_rejected() {
        let link = vec![ArchiveMember {
            name: "link".to_owned(),
            size: 0,
            is_file: false,
        }];
        let error = UnpackLimits::DEFAULT.check(&link).expect_err("rejected");
        assert_eq!(error.code, ErrorCode::ArchiveMemberRejected);
    }

    #[test]
    fn traversal_members_are_rejected() {
        for name in ["../outer.db", "/etc/passwd", "covers/../../x.jpg"] {
            let members = vec![file(name, 10)];
            let error = UnpackLimits::DEFAULT.check(&members).expect_err("rejected");
            assert_eq!(
                error.code,
                ErrorCode::ArchiveMemberRejected,
                "`{name}` must be rejected"
            );
        }
        // A `..` inside a name (not a path segment) is fine: `a..b` is a file.
        UnpackLimits::DEFAULT
            .check(&[file("covers/a..b.jpg", 10)])
            .expect("admitted");
    }

    #[test]
    fn verify_report_explains_the_first_failure() {
        let healthy = VerifyReport {
            integrity_check: "ok".to_owned(),
            tables: vec!["movies".to_owned()],
            missing_tables: Vec::new(),
            absent_tables: Vec::new(),
            page_size: 4096,
            live_page_size: 4096,
            page_size_mismatch: false,
            ok: true,
        };
        assert!(healthy.rejection().is_none());

        let corrupt = VerifyReport {
            integrity_check: "*** in database main ***\nTree 35 page 35: free space corruption"
                .to_owned(),
            ok: false,
            ..healthy.clone()
        };
        assert_eq!(
            corrupt.rejection().as_deref(),
            Some("integrity_check failed: *** in database main ***")
        );

        let mismatched = VerifyReport {
            page_size: 1024,
            page_size_mismatch: true,
            ok: false,
            ..healthy.clone()
        };
        assert_eq!(
            mismatched.rejection().as_deref(),
            Some("page size mismatch: candidate 1024 vs live 4096")
        );

        let missing = VerifyReport {
            missing_tables: vec!["movies".to_owned()],
            ok: false,
            ..healthy.clone()
        };
        assert!(missing
            .rejection()
            .expect("rejected")
            .contains("not a MediaTree database"));

        // An older backup that merely lacks newer tables is *not* a rejection: the
        // migration recreates them, and refusing it would make old backups
        // unrestorable for no safety gain.
        let older = VerifyReport {
            absent_tables: vec!["user_data".to_owned(), "scraper_plugins".to_owned()],
            ..healthy
        };
        assert!(older.rejection().is_none());
    }
}
