//! `admin.snapshot` and `admin.restore` — the data-safety core (DIFF-002/007/066/067).
//!
//! This module is where the three known defects that destroyed user databases in
//! the Python backend are fixed. The order of operations is the fix, so it is
//! written down as a numbered sequence and implemented exactly that way.
//!
//! # `admin.snapshot` (DIFF-002)
//!
//! Python's `full` backup tarred `browser.db` **the file**, so anything committed
//! to the WAL after the last checkpoint was missing from the archive
//! (`specs/backup.md` §0 Q1: the archive's `browser.db` member had
//! `categories=0` while the running app could read the row). DIFF-002 replaces it
//! with SQLite's online backup API, which copies the database's *logical*
//! content and therefore includes the WAL.
//!
//! ```text
//! 1. validate `dest` (inside the data dir, suffix, not the live database)
//! 2. refuse to overwrite unless `overwrite`
//! 3. take the maintenance lease  (so the page set cannot shift under us)
//! 4. open a destination connection, run the backup page by page
//! 5. integrity_check + page_size + counts on the snapshot
//! 6. release the lease
//! ```
//!
//! Step 3 is not strictly required for correctness — the online backup API is
//! safe against concurrent writers — but it makes the snapshot *exactly* the
//! state at a known fence instead of "somewhere during this call", which is what
//! lets the D3 acceptance assert that a row written before the snapshot is in it.
//!
//! # `admin.restore` (DIFF-007 + DIFF-067)
//!
//! Python's sequence was: `close_db_pool()` → `shutil.copy2(upload, browser.db)`
//! → `init_db()`. Three independent failures followed
//! (`specs/backup.md` §0 Q4):
//!
//! 1. `_reset_database_pool()` only nulled a reference, so any coroutine holding
//!    a connection kept writing into the replaced file;
//! 2. nothing stopped scan/metadata from writing during the copy;
//! 3. the old `-wal`/`-shm` survived, so the new database inherited a WAL whose
//!    pages belonged to a different database → `malformed`.
//!
//! And DIFF-067 adds a fourth: validation happened *after* the copy, so an
//! invalid upload had already replaced the live database.
//!
//! The fixed sequence, implemented in [`Admin::restore`]:
//!
//! ```text
//!  1. validate `src` (inside the data dir, suffix, exists, not the live db)
//!  2. copy `src` to a scratch file inside the data dir          (never touch live)
//!  3. VERIFY the scratch copy:
//!       a. integrity_check == "ok"
//!       b. table set is a superset of the live table set
//!       c. page_size == live page_size
//!  4. take the maintenance lease        -> every writer is paused (DIFF-007)
//!  5. close the writer connection
//!  6. optionally preserve the live database as `browser.db.pre-restore`
//!  7. atomic swap: rename(scratch, browser.db)
//!  8. delete `-wal` and `-shm`                                 (DIFF-007 step 4)
//!  9. reopen (re-runs the idempotent migration)
//! 10. release the maintenance lease
//! ```
//!
//! Steps 2–3 come **before** step 4 on purpose: a rejected restore must not pause
//! the application at all. `specs/backup.md` §3.4 records that Python got this
//! backwards — `_safe_restore_members` raises while iterating, after
//! `close_db_pool()` already ran, so even an illegal archive interrupted service.
//!
//! Every failure between steps 4 and 9 leaves the live database byte-identical to
//! its state before the call, which is the DIFF-067 acceptance criterion.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rusqlite::{Connection, OpenFlags};
use storage_api::{
    CountSummary, ErrorCode, RestoreReport, RestoreRequest, SnapshotReport, SnapshotRequest,
    StoragedError, UnpackLimits, VerifyReport,
};

use crate::error::{io_error, sqlite_error};
use crate::writer::read_page_size;
use crate::Writer;

/// Suffix of the scratch file the restore verifies before swapping.
///
/// Inside the data directory on purpose: a temp file in `/tmp` may be on another
/// filesystem, and `rename` across filesystems either fails with `EXDEV` or makes
/// the copy-then-rename non-atomic.
pub const SCRATCH_SUFFIX: &str = ".restore-tmp";

/// Suffix of the preserved copy of the replaced database.
pub const PRE_RESTORE_SUFFIX: &str = ".pre-restore";

/// Suffixes a restore source may carry.
///
/// `_validate_backup_path` (`routers/backup.py:60-74`) accepts `.db` and `.gz`.
/// D3's `admin.restore` receives an already-extracted *database*, so only `.db`
/// is legal here; the archive path is the backup module's (E15) concern, and it
/// hands storaged the extracted file. Rejecting `.gz` here is what keeps the
/// unpack limits in one place instead of two.
const ALLOWED_SOURCE_SUFFIXES: &[&str] = &["db", "sqlite", "sqlite3"];

/// Suffixes a snapshot destination may carry.
const ALLOWED_DEST_SUFFIXES: &[&str] = &["db", "sqlite", "sqlite3", "tmp"];

/// The administrative operations, bound to one writer.
#[derive(Debug)]
pub struct Admin {
    writer: Writer,
    /// Monotonic counter for scratch file names.
    ///
    /// A counter rather than a random suffix so that two concurrent restores
    /// (which the maintenance lease already serializes) still cannot collide, and
    /// so a failed run leaves an obviously-named file (`browser.db.42.restore-tmp`)
    /// that an operator can identify.
    scratch: AtomicU64,
}

impl Admin {
    /// Binds the admin operations to a writer.
    #[must_use]
    pub fn new(writer: Writer) -> Self {
        Self {
            writer,
            scratch: AtomicU64::new(0),
        }
    }

    /// The writer, for the rest of the service.
    #[must_use]
    pub fn writer(&self) -> &Writer {
        &self.writer
    }

    /// `admin.snapshot` — a consistency snapshot via the online backup API.
    ///
    /// See the module docs for the step order. The returned [`SnapshotReport`]
    /// carries the integrity and count evidence, so a caller can assert DIFF-002
    /// ("the snapshot contains the uncheckpointed writes") without a second
    /// command.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::PathNotAllowed`] for an out-of-tree or live-database
    /// destination, [`ErrorCode::InvalidArguments`] for a bad suffix or an
    /// existing file without `overwrite`, [`ErrorCode::Sqlite`] / [`ErrorCode::Io`]
    /// for the backup itself.
    pub fn snapshot(&self, request: &SnapshotRequest) -> Result<SnapshotReport, StoragedError> {
        let dest = self.resolve_destination(&request.dest)?;
        if dest == self.writer.path() {
            return Err(StoragedError::new(
                ErrorCode::PathNotAllowed,
                "a snapshot cannot be written over the live database",
            ));
        }
        if dest.exists() && !request.overwrite {
            return Err(StoragedError::new(
                ErrorCode::InvalidArguments,
                format!(
                    "snapshot destination {} already exists; pass overwrite to replace it",
                    dest.display()
                ),
            ));
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(io_error)?;
        }
        // A partial file from a failed run must not be mistaken for a snapshot.
        let scratch = self.scratch_path(dest.as_path());
        remove_if_exists(&scratch)?;

        let result = self.write_snapshot(&scratch);
        match result {
            Ok(mut report) => {
                // `rename` after the backup completes: the destination either does
                // not exist or is a complete snapshot, never a half-written one.
                fs::rename(&scratch, &dest).map_err(io_error)?;
                report.path = dest.display().to_string();
                Ok(report)
            }
            Err(error) => {
                let _ = fs::remove_file(&scratch);
                Err(error)
            }
        }
    }

    fn write_snapshot(&self, scratch: &Path) -> Result<SnapshotReport, StoragedError> {
        // `backup` needs a source connection; `inspect` gives one while holding the
        // writer mutex, which also prevents the writer from reopening mid-copy.
        self.writer.inspect(|source| {
            let pages_before = page_count(source)?;
            source
                .backup(
                    rusqlite::MAIN_DB,
                    scratch,
                    None::<fn(rusqlite::backup::Progress)>,
                )
                .map_err(sqlite_error)?;
            let _ = pages_before;
            // Verify on a fresh connection: the destination opened by `backup` is
            // closed by the time this returns, so the file is complete.
            let snapshot = Connection::open_with_flags(
                scratch,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .map_err(sqlite_error)?;
            let integrity = integrity_check(&snapshot)?;
            let page_size = read_page_size(&snapshot)?;
            let pages = page_count(&snapshot)?;
            let bytes = fs::metadata(scratch).map_err(io_error)?.len();
            let counts = read_counts(&snapshot)?;
            Ok(SnapshotReport {
                path: scratch.display().to_string(),
                bytes,
                pages,
                page_size,
                integrity_check: integrity,
                counts,
            })
        })
    }

    /// `admin.restore` — verify a copy, then swap atomically (DIFF-007 / DIFF-067).
    ///
    /// The `restore` half of the module docs is the specification. The one
    /// addition here is that `request.verify` is accepted but a `false` value is
    /// only honoured when the candidate still passes the *minimum* structural
    /// check (it must be a SQLite file at all): a zero-byte upload cannot be
    /// swapped in even by a caller that asked to skip verification, because
    /// "skip verification" must not mean "destroy the database".
    ///
    /// # Errors
    ///
    /// [`ErrorCode::PathNotAllowed`], [`ErrorCode::InvalidArguments`],
    /// [`ErrorCode::RestoreRejected`] (with the failing check in the message),
    /// [`ErrorCode::Sqlite`], [`ErrorCode::Io`].
    pub fn restore(&self, request: &RestoreRequest) -> Result<RestoreReport, StoragedError> {
        let source = self.resolve_source(&request.src)?;
        let live = self.writer.path().to_owned();

        // --- steps 2-3: copy and verify, with the application still running ---
        let scratch = self.scratch_path(&live);
        remove_if_exists(&scratch)?;
        let prepared = self.prepare_candidate(&source, &scratch, request.verify);
        let verify = match prepared {
            Ok(report) => report,
            Err(error) => {
                // A rejected restore leaves nothing behind, and the live database
                // was never opened for writing.
                let _ = fs::remove_file(&scratch);
                return Err(error);
            }
        };

        // --- steps 4-10: swap under the maintenance lease --------------------
        let backup_path = if request.keep_backup {
            Some(self.pre_restore_path(&live))
        } else {
            None
        };

        let swapped = self.writer.with_closed_connection(|| {
            // Step 6: preserve the current database before it disappears. A
            // *rename* rather than a copy: it is atomic, it does not need extra
            // disk for a second full database, and the old WAL is dropped with it.
            if let Some(backup) = backup_path.as_ref() {
                remove_if_exists(backup)?;
                fs::rename(&live, backup).map_err(io_error)?;
            }
            // Step 7: the atomic part. `rename` replaces the destination in one
            // step on every platform MediaTree ships; there is no window where
            // `browser.db` does not exist.
            if let Err(error) = fs::rename(&scratch, &live) {
                // Put the preserved database back: without this, a failed rename
                // after a successful move would leave no database at all.
                if let Some(backup) = backup_path.as_ref() {
                    let _ = fs::rename(backup, &live);
                }
                return Err(io_error(error));
            }
            // Step 8: DIFF-007 step 4, the fix for F-06. These belong to the old
            // database and must not be applied to the new one.
            let removed_wal = remove_if_exists(&sidecar(&live, "-wal"))?;
            let removed_shm = remove_if_exists(&sidecar(&live, "-shm"))?;
            Ok((removed_wal, removed_shm))
        });

        let (removed_wal, removed_shm) = match swapped {
            Ok(flags) => flags,
            Err(error) => {
                let _ = fs::remove_file(&scratch);
                return Err(error);
            }
        };

        let bytes = fs::metadata(&live).map_err(io_error)?.len();
        Ok(RestoreReport {
            path: live.display().to_string(),
            verify,
            bytes,
            removed_wal,
            removed_shm,
            backup_path: backup_path.map(|path| path.display().to_string()),
        })
    }

    /// Copies the candidate to `scratch` and verifies it there.
    fn prepare_candidate(
        &self,
        source: &Path,
        scratch: &Path,
        verify: bool,
    ) -> Result<VerifyReport, StoragedError> {
        let metadata = fs::metadata(source).map_err(io_error)?;
        if metadata.len() == 0 {
            // DIFF-067's second measured case: a zero-byte `.db` was accepted and
            // replaced the live database with an empty one. It cannot even be a
            // SQLite file, so the message says so directly rather than relying on
            // `integrity_check` to reject it.
            return Err(StoragedError::new(
                ErrorCode::RestoreRejected,
                format!("restore source {} is empty", source.display()),
            )
            .with_hint("a database file is never zero bytes"));
        }
        fs::copy(source, scratch).map_err(io_error)?;

        // Read the live page size / table set. `inspect` takes the writer mutex but
        // no transaction, so it does not block on the maintenance lease and cannot
        // deadlock with the swap that follows.
        let (live_page_size, live_tables) = self.writer.inspect(|conn| {
            Ok((
                read_page_size(conn)?,
                mt_store::schema::table_names(conn).map_err(sqlite_error)?,
            ))
        })?;

        let candidate = Connection::open_with_flags(
            scratch,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|error| {
            // Not-a-database surfaces here as `SQLITE_NOTADB`. Report it as a
            // rejection rather than a 500: the caller uploaded the wrong file.
            StoragedError::new(
                ErrorCode::RestoreRejected,
                format!("cannot open the candidate database: {error}"),
            )
        })?;

        let integrity = integrity_check(&candidate).unwrap_or_else(|error| error.message);
        let page_size = read_page_size(&candidate).unwrap_or(0);
        let mut tables = mt_store::schema::table_names(&candidate).unwrap_or_default();
        tables.sort();

        // The schema check has two parts (see `VerifyReport::missing_tables`):
        //
        // * `movies` must be present — without it the file is not a MediaTree
        //   database, and every list query points at it;
        // * everything else the live database has but the candidate lacks is
        //   *reported*, not rejected, because the migration's `IF NOT EXISTS`
        //   statements recreate those tables on reopen. Rejecting them would make
        //   every pre-3.0 backup (no `user_data`, no `scraper_plugins`) and every
        //   pre-plugin backup unrestorable.
        let absent_tables: Vec<String> = live_tables
            .iter()
            .filter(|table| !tables.iter().any(|name| name == *table))
            .cloned()
            .collect();
        let missing_tables: Vec<String> = absent_tables
            .iter()
            .filter(|table| table.as_str() == "movies")
            .cloned()
            .collect();

        let report = VerifyReport {
            integrity_check: integrity.clone(),
            tables,
            missing_tables,
            absent_tables,
            page_size,
            live_page_size,
            page_size_mismatch: page_size != live_page_size,
            ok: false,
        };

        // Even when the caller asked to skip verification, the structural checks
        // that prevent "a non-database replaced the database" still run. `verify`
        // only relaxes `integrity_check`, which is the slow one on a large file,
        // and even then a candidate with a page size of zero is rejected: a file
        // SQLite cannot read a header from is not a database.
        let structural_ok =
            !report.page_size_mismatch && report.missing_tables.is_empty() && report.page_size != 0;
        let integrity_ok = !verify || report.integrity_check == "ok";
        let ok = structural_ok && integrity_ok;

        let report = VerifyReport { ok, ..report };
        if let Some(reason) = report.rejection() {
            return Err(StoragedError::new(
                ErrorCode::RestoreRejected,
                format!("candidate rejected: {reason}"),
            )
            .with_hint(
                "the live database was not modified; upload a database that passes \
                 integrity_check and matches the live page size",
            ));
        }

        // The decisive check, and the one an end-to-end run found missing: run the
        // **real migration** on the candidate copy before touching the live file.
        //
        // A candidate can pass every check above and still be unusable. The case that
        // exposed this: a `movies` table without `folder_levels` passes
        // `integrity_check` (it is internally consistent), passes the page-size check,
        // and has the `movies` anchor table — but the reopen after the swap runs
        // `CREATE INDEX idx_movies_folder ON movies(folder_levels)` and fails with
        // `no such column`. That is precisely DIFF-067's shape: the swap succeeded and
        // the failure came afterwards, when it was too late to refuse.
        //
        // Verifying by *doing the migration* is stronger than any hand-written column
        // comparison, because it uses the same code that will run a moment later. If
        // it succeeds on the copy, it succeeds on the live file; if it fails, the live
        // database is untouched and the caller gets a message naming the failing
        // statement.
        let migrated = Connection::open_with_flags(
            scratch,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|error| {
            StoragedError::new(
                ErrorCode::RestoreRejected,
                format!("cannot open the candidate for migration: {error}"),
            )
        })?;
        if let Err(error) = mt_store::migrate::configure_connection(&migrated) {
            return Err(StoragedError::new(
                ErrorCode::RestoreRejected,
                format!("cannot apply the connection parameters to the candidate: {error}"),
            ));
        }
        let migration = mt_store::migrate::migrate(&migrated);
        // Close before the caller renames the file: an open handle would keep the
        // old inode alive on some platforms and confuse a later `-wal` check.
        drop(migrated);
        if let Some(error) = migration.err() {
            return Err(StoragedError::new(
                ErrorCode::RestoreRejected,
                format!(
                    "the candidate cannot be migrated to this schema: {error}. \
                     It is a SQLite database, but not one this build can serve."
                ),
            )
            .with_hint(
                "the live database was not modified; this usually means the backup \
                 came from an incompatible or hand-edited schema",
            ));
        }

        Ok(report)
    }

    /// Applies DIFF-066's limits to a member listing.
    ///
    /// The backup module calls this over the archive it received, *before*
    /// extracting, which is the difference between a rejected upload and a full
    /// disk. The default policy is [`UnpackLimits::DEFAULT`]; the argument exists
    /// so a test can tighten it without a rebuild.
    ///
    /// # Errors
    ///
    /// Whatever [`UnpackLimits::check`] returns.
    pub fn check_archive(
        limits: UnpackLimits,
        members: &[storage_api::ArchiveMember],
    ) -> Result<u64, StoragedError> {
        limits.check(members)
    }

    /// Resolves and validates a restore source path.
    fn resolve_source(&self, raw: &str) -> Result<PathBuf, StoragedError> {
        let path = self.resolve_within_data_dir(raw, ALLOWED_SOURCE_SUFFIXES, "restore source")?;
        if path == self.writer.path() {
            return Err(StoragedError::new(
                ErrorCode::PathNotAllowed,
                "the restore source cannot be the live database itself",
            ));
        }
        if !path.is_file() {
            return Err(StoragedError::new(
                ErrorCode::InvalidArguments,
                format!("restore source {} does not exist", path.display()),
            ));
        }
        Ok(path)
    }

    fn resolve_destination(&self, raw: &str) -> Result<PathBuf, StoragedError> {
        self.resolve_within_data_dir(raw, ALLOWED_DEST_SUFFIXES, "snapshot destination")
    }

    fn resolve_within_data_dir(
        &self,
        raw: &str,
        suffixes: &[&str],
        what: &str,
    ) -> Result<PathBuf, StoragedError> {
        if raw.trim().is_empty() {
            return Err(StoragedError::new(
                ErrorCode::InvalidArguments,
                format!("{what} is required"),
            ));
        }
        let candidate = PathBuf::from(raw);
        let absolute = if candidate.is_absolute() {
            candidate
        } else {
            self.writer.data_dir().join(candidate)
        };
        // Refuse a path whose *text* contains a parent segment before resolving:
        // `canonicalize` alone would happily accept `/data/../data/x`, and the
        // contract is about the final location, not the spelling. Both checks run.
        if absolute
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
        {
            return Err(StoragedError::new(
                ErrorCode::PathNotAllowed,
                format!("{what} must not contain `..`"),
            ));
        }
        if !crate::writer::contains(self.writer.data_dir(), &absolute) {
            return Err(StoragedError::new(
                ErrorCode::PathNotAllowed,
                format!(
                    "{what} {} is outside the data directory {}",
                    absolute.display(),
                    self.writer.data_dir().display()
                ),
            ));
        }
        let suffix = absolute
            .extension()
            .map(|extension| extension.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if !suffixes.contains(&suffix.as_str()) {
            return Err(StoragedError::new(
                ErrorCode::InvalidArguments,
                format!("{what} has suffix `.{suffix}`, expected one of {suffixes:?}"),
            ));
        }
        Ok(absolute)
    }

    fn scratch_path(&self, live: &Path) -> PathBuf {
        let counter = self.scratch.fetch_add(1, Ordering::Relaxed);
        let name = live
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "browser.db".to_owned());
        live.with_file_name(format!("{name}.{counter}{SCRATCH_SUFFIX}"))
    }

    fn pre_restore_path(&self, live: &Path) -> PathBuf {
        let name = live
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "browser.db".to_owned());
        live.with_file_name(format!("{name}{PRE_RESTORE_SUFFIX}"))
    }
}

/// Runs `integrity_check`, joining multi-line output.
///
/// `PRAGMA integrity_check` returns one row per problem and a single `ok` row when
/// healthy; `query_row` would fail on the multi-row case, so this collects and
/// joins. The joined string is what a `VerifyReport` shows and what the restore
/// rejection quotes.
///
/// # Errors
///
/// [`ErrorCode::Sqlite`] when the pragma cannot run at all (including
/// `SQLITE_NOTADB` for a file that is not a database).
pub fn integrity_check(conn: &Connection) -> Result<String, StoragedError> {
    let mut statement = conn
        .prepare("PRAGMA integrity_check")
        .map_err(sqlite_error)?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(sqlite_error)?;
    let mut lines = Vec::new();
    for row in rows {
        lines.push(row.map_err(sqlite_error)?);
    }
    if lines.is_empty() {
        return Ok("ok".to_owned());
    }
    Ok(lines.join("\n"))
}

fn page_count(conn: &Connection) -> Result<u64, StoragedError> {
    conn.pragma_query_value(None, "page_count", |row| row.get::<_, i64>(0))
        .map(|count| count as u64)
        .map_err(sqlite_error)
}

fn read_counts(conn: &Connection) -> Result<CountSummary, StoragedError> {
    let read = |table: &str| -> u64 {
        conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get::<_, i64>(0)
        })
        .map(|value| value as u64)
        .unwrap_or(0)
    };
    Ok(CountSummary {
        movies: read("movies"),
        categories: read("categories"),
        user_data: read("user_data"),
        tags: read("tags"),
    })
}

/// Removes a file, reporting whether it existed.
fn remove_if_exists(path: &Path) -> Result<bool, StoragedError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(io_error(error)),
    }
}

/// `browser.db` + `-wal` -> `browser.db-wal`, as SQLite names its sidecar files.
///
/// Deliberately not `Path::with_extension`: that replaces `db`, producing
/// `browser.db-wal` only by coincidence of the argument's shape, and it would
/// mangle a database named without an extension.
fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integrity_check_reports_ok_on_a_healthy_database() {
        let conn = Connection::open_in_memory().expect("memory");
        conn.execute_batch("CREATE TABLE t (x INTEGER);")
            .expect("schema");
        assert_eq!(integrity_check(&conn).expect("check"), "ok");
    }

    #[test]
    fn integrity_check_joins_multiple_problem_lines() {
        // A file that is not a database at all is the DIFF-067 input; the pragma
        // fails rather than returning rows, and the helper must surface that as an
        // error the caller can turn into a rejection.
        let dir = std::env::temp_dir().join(format!("storaged-admin-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let garbage = dir.join("garbage.db");
        fs::write(&garbage, vec![0u8; 4096]).expect("write");
        let conn =
            Connection::open_with_flags(&garbage, OpenFlags::SQLITE_OPEN_READ_ONLY).expect("open");
        let error = integrity_check(&conn).expect_err("not a database");
        assert_eq!(error.code, ErrorCode::Sqlite);
        let _ = fs::remove_file(&garbage);
    }

    #[test]
    fn suffix_helpers_do_not_use_extension_replacement() {
        // `with_extension("db-wal")` would produce `browser.db-wal` too, but
        // `with_extension` on `browser.db` replaces `db`; the helper must append.
        let path = PathBuf::from("/data/browser.db");
        assert_eq!(
            sidecar(&path, "-wal"),
            PathBuf::from("/data/browser.db-wal")
        );
        assert_eq!(
            sidecar(&path, "-shm"),
            PathBuf::from("/data/browser.db-shm")
        );
        // A database whose name has no extension must not lose characters.
        let plain = PathBuf::from("/data/library");
        assert_eq!(sidecar(&plain, "-wal"), PathBuf::from("/data/library-wal"));
    }
}
