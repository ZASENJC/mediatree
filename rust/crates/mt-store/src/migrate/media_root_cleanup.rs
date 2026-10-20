//! One-shot data migration for `media_root = ''` rows (DIFF-009).
//!
//! ## What Python does
//!
//! `backend/app/main.py:75-105` (`run_startup_scan`) runs on **every** startup
//! that has at least one row in `library_settings`:
//!
//! ```python
//! db = await get_db()
//! await db.execute("DELETE FROM movies WHERE media_root = ''")
//! await db.commit()
//! ```
//!
//! `movies.media_root` has `DEFAULT ''` (`migrations.py:22`), so rows written
//! by a scan that ran before `media_root` existed carry the empty string. The
//! deletion is meant as a one-off cleanup for those rows, but because it runs on
//! every startup it also silently deletes *any* row that a scan just wrote
//! without a root (`01-findings.md` F-08: records can be orphaned, and it
//! bypasses the five cleanup guards in `cleanup_deleted_files`).
//!
//! ## What DIFF-009 asks for
//!
//! Run the cleanup **once**, on the first Rust startup, and record a marker so
//! it never runs again. `09-diff-registry.md` says the marker lives in
//! `runtime.db`.
//!
//! ## Where the marker actually lives
//!
//! `runtime.db` does not exist yet in the D1 slice (C4/C6 own it), and D1 must
//! not invent schema in `browser.db` (`05-data-compat.md` §1 forbids new tables,
//! columns, indexes and triggers there). So the marker is stored in
//! `runtime.db`'s own ledger table, created by [`RuntimeDb::open`] with
//! `CREATE TABLE IF NOT EXISTS`:
//!
//! ```sql
//! CREATE TABLE IF NOT EXISTS data_migrations (
//!     id         TEXT PRIMARY KEY,
//!     applied_at TEXT NOT NULL DEFAULT (datetime('now'))
//! );
//! ```
//!
//! `runtime.db` is a *new* file (`05-data-compat.md` §6), it never ships in the
//! Python image, and Python ignores it entirely, so this table cannot break the
//! Python rollback path. It is also the right long-term home: D2/D3 need
//! one-shot data migrations too, and C6's task/event tables will live next to
//! it.
//!
//! **Hand-off point for C4/C6:** the ledger is behind [`MigrationLedger`]. If
//! the host later ships a canonical `schema_migrations`-style table, implement
//! [`MigrationLedger`] for it and pass that instead of [`RuntimeDb`]; nothing
//! else in this module changes, and the marker id ([`MEDIA_ROOT_EMPTY_CLEANUP`])
//! must be preserved so an already-migrated database is not cleaned twice.
//!
//! ## Ordering and crash safety
//!
//! The marker is written **after** the `DELETE` commits. A crash between the
//! two makes the next run repeat a `DELETE` that has nothing left to remove
//! (rows created afterwards always carry a `media_root`), so the crash window
//! is harmless; the reverse order would lose the cleanup permanently.

use rusqlite::{Connection, Error as SqliteError, OptionalExtension};

/// Marker id. Never rename: an existing marker must keep suppressing the
/// cleanup across upgrades (ADR-009: database files outlive an app package).
pub const MEDIA_ROOT_EMPTY_CLEANUP: &str = "media_root_empty_cleanup@1";

/// The one-time cleanup statement, copied verbatim from `main.py:83`.
pub const MEDIA_ROOT_EMPTY_DELETE: &str = "DELETE FROM movies WHERE media_root = ''";

/// DDL for the `runtime.db` ledger table. `IF NOT EXISTS`, so it is safe to run
/// on every startup.
pub const RUNTIME_LEDGER_DDL: &str = "CREATE TABLE IF NOT EXISTS data_migrations (
            id TEXT PRIMARY KEY,
            applied_at TEXT NOT NULL DEFAULT (datetime('now'))
        )";

/// Where one-shot migration markers are stored.
///
/// Implemented by [`RuntimeDb`] for `runtime.db`; C6 can provide its own
/// implementation once the canonical runtime schema lands.
pub trait MigrationLedger {
    /// Returns `true` when `id` has been recorded.
    ///
    /// # Errors
    ///
    /// Propagates SQLite failures.
    fn is_applied(&self, id: &str) -> Result<bool, SqliteError>;

    /// Records `id`. Must be a no-op when `id` already exists.
    ///
    /// # Errors
    ///
    /// Propagates SQLite failures.
    fn mark_applied(&self, id: &str) -> Result<(), SqliteError>;
}

/// Borrowed handle to `runtime.db` acting as the migration ledger.
#[derive(Debug)]
pub struct RuntimeDb<'a> {
    conn: &'a Connection,
}

impl<'a> RuntimeDb<'a> {
    /// Wraps a `runtime.db` connection and makes sure the ledger table exists.
    ///
    /// # Errors
    ///
    /// Propagates SQLite failures from the `CREATE TABLE IF NOT EXISTS`.
    pub fn open(conn: &'a Connection) -> Result<Self, SqliteError> {
        conn.execute_batch(RUNTIME_LEDGER_DDL)?;
        Ok(Self { conn })
    }
}

impl MigrationLedger for RuntimeDb<'_> {
    fn is_applied(&self, id: &str) -> Result<bool, SqliteError> {
        let found: Option<i64> = self
            .conn
            .query_row("SELECT 1 FROM data_migrations WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .optional()?;
        Ok(found.is_some())
    }

    fn mark_applied(&self, id: &str) -> Result<(), SqliteError> {
        self.conn.execute(
            "INSERT OR IGNORE INTO data_migrations (id) VALUES (?1)",
            [id],
        )?;
        Ok(())
    }
}

/// Result of [`run_once`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CleanupReport {
    /// Whether the `DELETE` actually ran in this call.
    pub ran: bool,
    /// Rows removed by this call (`0` when `ran` is `false`).
    pub removed: u64,
}

/// Runs the `media_root = ''` cleanup unless the marker is already present.
///
/// Both writes happen in `browser.db` and `runtime.db` respectively, each on its
/// own connection, so there is no cross-database transaction ([`run_once`] runs
/// the `DELETE` first, then marks it).
///
/// # Errors
///
/// Returns [`CleanupError`] when either database rejects the operation.
pub fn run_once<L: MigrationLedger>(
    conn: &Connection,
    ledger: &L,
) -> Result<CleanupReport, CleanupError> {
    if ledger
        .is_applied(MEDIA_ROOT_EMPTY_CLEANUP)
        .map_err(CleanupError::Ledger)?
    {
        return Ok(CleanupReport::default());
    }
    let removed = conn.execute(MEDIA_ROOT_EMPTY_DELETE, [])? as u64;
    ledger
        .mark_applied(MEDIA_ROOT_EMPTY_CLEANUP)
        .map_err(CleanupError::Ledger)?;
    Ok(CleanupReport { ran: true, removed })
}

/// Fidelity version of [`run_once`]: Python only performs the delete when at
/// least one library is configured (`main.py:62` guards `run_startup_scan` with
/// `await has_any_library_setting()`).
///
/// Skipping is *not* recorded in the ledger, so a database that had no library
/// on the first Rust start still gets cleaned once a library is configured —
/// exactly the behaviour Python has today, minus the repetition.
///
/// # Errors
///
/// Returns [`CleanupError`] when either query fails.
pub fn run_once_if_libraries_configured<L: MigrationLedger>(
    conn: &Connection,
    ledger: &L,
) -> Result<CleanupReport, CleanupError> {
    let libraries: i64 = conn.query_row("SELECT COUNT(*) FROM library_settings", [], |row| {
        row.get(0)
    })?;
    if libraries == 0 {
        return Ok(CleanupReport::default());
    }
    run_once(conn, ledger)
}

/// Failure of the one-shot cleanup.
#[derive(Debug)]
pub enum CleanupError {
    /// `browser.db` rejected the `DELETE`.
    Browser(SqliteError),
    /// `runtime.db` rejected the ledger access.
    Ledger(SqliteError),
}

impl From<SqliteError> for CleanupError {
    // The `?` sites cannot tell the two databases apart, so default to the
    // browser side; the ledger calls are wrapped explicitly below.
    fn from(error: SqliteError) -> Self {
        CleanupError::Browser(error)
    }
}

impl std::fmt::Display for CleanupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CleanupError::Browser(error) => write!(f, "browser.db cleanup failed: {error}"),
            CleanupError::Ledger(error) => write!(f, "runtime.db ledger failed: {error}"),
        }
    }
}

impl std::error::Error for CleanupError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            CleanupError::Browser(error) | CleanupError::Ledger(error) => Some(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn browser() -> Connection {
        let conn = Connection::open_in_memory().expect("browser db");
        crate::migrate::migrate(&conn).expect("schema");
        conn
    }

    fn runtime() -> Connection {
        Connection::open_in_memory().expect("runtime db")
    }

    #[test]
    fn marker_is_recorded_and_reported() {
        let runtime = runtime();
        let ledger = RuntimeDb::open(&runtime).expect("ledger");

        assert!(!ledger.is_applied(MEDIA_ROOT_EMPTY_CLEANUP).expect("read"));
        ledger.mark_applied(MEDIA_ROOT_EMPTY_CLEANUP).expect("mark");
        assert!(ledger.is_applied(MEDIA_ROOT_EMPTY_CLEANUP).expect("read"));
    }

    #[test]
    fn libraries_configured_gate_does_not_mark_when_skipped() {
        let browser = browser();
        let runtime = runtime();
        let ledger = RuntimeDb::open(&runtime).expect("ledger");
        browser
            .execute_batch(
                "INSERT INTO movies (path, code, media_root) VALUES ('/m/a.mkv', 'A-1', '')",
            )
            .expect("seed");

        let skipped = run_once_if_libraries_configured(&browser, &ledger).expect("gate");
        assert!(!skipped.ran);
        assert!(
            !ledger.is_applied(MEDIA_ROOT_EMPTY_CLEANUP).expect("read"),
            "a skipped run must stay unmarked so a later start still cleans"
        );

        browser
            .execute_batch("INSERT INTO library_settings (media_root) VALUES ('/m')")
            .expect("library");
        let ran = run_once_if_libraries_configured(&browser, &ledger).expect("gate");
        assert!(ran.ran);
        assert_eq!(ran.removed, 1);
    }

    #[test]
    fn delete_statement_matches_python_verbatim() {
        assert_eq!(
            MEDIA_ROOT_EMPTY_DELETE,
            "DELETE FROM movies WHERE media_root = ''"
        );
    }
}
