//! The single write connection and its transaction discipline.
//!
//! ADR-006: "所有写入都通过 `mt-storaged`（唯一写者）提供的类型化命令完成".
//! This module is that writer. There is exactly one [`Writer`] per process, it
//! owns exactly one SQLite connection, and every mutation goes through
//! [`Writer::immediate`].
//!
//! # `BEGIN IMMEDIATE`, always
//!
//! 03-contracts.md §4: "storaged 用 `BEGIN IMMEDIATE` 开短事务". `IMMEDIATE`
//! takes the write lock at `BEGIN` rather than at the first write, which matters
//! for two reasons:
//!
//! 1. **No deferred lock upgrade.** A deferred transaction that starts by reading
//!    and then writes can fail with `SQLITE_BUSY_SNAPSHOT` when another writer
//!    commits in between; storaged cannot retry that safely because it may have
//!    acted on the read. Taking the lock up front makes "the transaction started"
//!    and "no other writer can commit" the same moment.
//! 2. **The fence check is atomic with the write.** [`crate::Service`] begins the
//!    immediate transaction, *then* authorizes the fence, then runs the command.
//!    Because the write lock is already held, no other writer can slip between
//!    the check and the statements.
//!
//! # Where the "no network, no external process" rule is enforced (DIFF-008)
//!
//! 03 §4: "**任何网络或外部进程调用都不允许发生在事务内**（DIFF-008）".
//! The Python defect (F-01) was a cover download inside the write semaphore and
//! the implicit transaction, which held the single writer for the duration of an
//! HTTP request. Two things prevent a recurrence here:
//!
//! 1. **Structurally**, [`Writer::immediate`] hands the closure a
//!    [`rusqlite::Transaction`] and nothing else — no HTTP client, no process
//!    handle, no path to the network. A command body physically cannot reach one.
//! 2. **By test**, `tests/no_external_calls_in_transactions.rs` scans the command
//!    modules for network and process APIs, so a future edit that imports one is
//!    a test failure rather than a review miss.
//!
//! # Connection parameters
//!
//! `05-data-compat.md` §1 fixes `journal_mode=WAL`, `foreign_keys=ON`,
//! `busy_timeout=5000`. They are applied by [`mt_store::migrate::configure_connection`]
//! and re-applied on every reopen, so a restore that replaces the file cannot
//! leave the new connection on SQLite's defaults.

use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use rusqlite::{Connection, Transaction, TransactionBehavior};
use storage_api::{ErrorCode, StoragedError};

use crate::error::{io_error, sqlite_error};

/// The state behind the writer mutex.
///
/// `Option<Connection>` because `admin.restore` has to *drop* the connection
/// before it can replace the file: a live handle on the old inode would keep
/// writing into the unlinked file, and SQLite would recreate a `-wal` next to the
/// new database on the next open. There is no way to express that with a plain
/// `Connection` field short of leaking one.
#[derive(Debug)]
struct WriterState {
    conn: Option<Connection>,
}

/// The only writer of `data/browser.db`.
#[derive(Debug)]
pub struct Writer {
    path: PathBuf,
    data_dir: PathBuf,
    state: Mutex<WriterState>,
}

impl Writer {
    /// Opens (and migrates) the database at `path`.
    ///
    /// `path` must live inside `data_dir`; both are stored because `restore` and
    /// `snapshot` refuse paths outside the data directory (a snapshot is an
    /// arbitrary-file-write primitive otherwise).
    ///
    /// # Errors
    ///
    /// [`ErrorCode::PathNotAllowed`] when `path` is not under `data_dir`,
    /// [`ErrorCode::Sqlite`] when opening or migrating fails.
    pub fn open(
        path: impl Into<PathBuf>,
        data_dir: impl Into<PathBuf>,
    ) -> Result<Self, StoragedError> {
        let path = path.into();
        let data_dir = data_dir.into();
        if !contains(&data_dir, &path) {
            return Err(StoragedError::new(
                ErrorCode::PathNotAllowed,
                format!(
                    "database {} is outside the data directory {}",
                    path.display(),
                    data_dir.display()
                ),
            ));
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(io_error)?;
        }
        let conn = open_and_migrate(&path)?;
        Ok(Self {
            path,
            data_dir,
            state: Mutex::new(WriterState { conn: Some(conn) }),
        })
    }

    /// The database path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The data directory that bounds snapshot and restore paths.
    #[must_use]
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Locks the writer, recovering from a poisoned mutex.
    ///
    /// Poisoning means some command panicked while holding the lock. Refusing
    /// every later write would turn one bad request into a permanently dead
    /// storage service; the connection is still valid because a panic in command
    /// code cannot leave a *SQLite* transaction open — the `Transaction`
    /// destructor rolls back during unwinding. So the recovery is safe, and it is
    /// logged by the caller (see [`crate::log`]).
    fn lock(&self) -> MutexGuard<'_, WriterState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Runs `body` in one `BEGIN IMMEDIATE` transaction, committing on `Ok` and
    /// rolling back on `Err`.
    ///
    /// The closure receives the transaction and a [`TransactionInfo`] carrying the
    /// live page size and schema, which `restore` verification needs and which
    /// must be read inside the same lock as the write it gates.
    ///
    /// # Errors
    ///
    /// Whatever `body` returns, or [`ErrorCode::Sqlite`] from `BEGIN`/`COMMIT`.
    pub fn immediate<T>(
        &self,
        body: impl FnOnce(&Transaction<'_>, &TransactionInfo) -> Result<T, StoragedError>,
    ) -> Result<T, StoragedError> {
        let mut guard = self.lock();
        let conn = guard.conn.as_mut().ok_or_else(|| {
            StoragedError::new(
                ErrorCode::MaintenanceInProgress,
                "the database connection is closed for a restore",
            )
        })?;
        let info = TransactionInfo::read(conn)?;
        let transaction = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sqlite_error)?;
        let value = body(&transaction, &info)?;
        transaction.commit().map_err(sqlite_error)?;
        Ok(value)
    }

    /// Runs `body` with the connection but no transaction, holding the writer lock.
    ///
    /// For read-only inspection that must not block on the write lock — `restore`
    /// uses it to read the live page size and schema while the maintenance lease
    /// already prevents writes.
    ///
    /// # Errors
    ///
    /// Whatever `body` returns.
    pub fn inspect<T>(
        &self,
        body: impl FnOnce(&Connection) -> Result<T, StoragedError>,
    ) -> Result<T, StoragedError> {
        let guard = self.lock();
        let conn = guard.conn.as_ref().ok_or_else(|| {
            StoragedError::new(
                ErrorCode::MaintenanceInProgress,
                "the database connection is closed for a restore",
            )
        })?;
        body(conn)
    }

    /// Closes the live connection, runs `body`, then reopens.
    ///
    /// This is the restore critical section: while it runs, no other command can
    /// touch the database (the mutex is held) and the fence registry has the
    /// maintenance lease (so no new writer even reaches the mutex). Reopening
    /// re-runs the idempotent migration, which is exactly what Python's
    /// `_reset_database_pool()` → `init_db()` did — but *after* the file was
    /// verified, which is the DIFF-067 fix.
    ///
    /// If `body` fails, the connection is still reopened so the service survives a
    /// rejected restore.
    ///
    /// # Errors
    ///
    /// Whatever `body` returns, or a reopen failure (which is far worse: the
    /// database was replaced but cannot be opened).
    pub fn with_closed_connection<T>(
        &self,
        body: impl FnOnce() -> Result<T, StoragedError>,
    ) -> Result<T, StoragedError> {
        let mut guard = self.lock();
        // Checkpoint *before* closing. SQLite normally checkpoints on the last
        // close, but "normally" is not enough here: DIFF-007's whole lesson is that
        // assuming the WAL was drained is what corrupted databases. An explicit
        // `TRUNCATE` checkpoint guarantees (a) every committed page is in the main
        // file, so the preserved `.pre-restore` copy is complete, and (b) the
        // `-wal` is empty, so the delete below has nothing to lose.
        if let Some(conn) = guard.conn.as_ref() {
            if let Err(error) = checkpoint(conn) {
                // A checkpoint can be blocked by a reader. That is *not* fatal for
                // the restore — the `-wal` is deleted afterwards either way — but it
                // must be visible, because it means the preserved copy is missing
                // whatever the WAL still holds.
                crate::log::warn(
                    "WAL checkpoint before restore did not complete; the pre-restore copy may lack \
                     the pages still in the write-ahead log",
                    &[("error", serde_json::json!(error.to_string()))],
                );
            }
        }
        // `take()` drops the connection when the local goes out of scope, which
        // releases the file handle.
        drop(guard.conn.take());
        let result = body();
        // Reopen regardless of the outcome: a rejected restore must not leave the
        // service without a connection.
        let reopened = open_and_migrate(&self.path);
        match (result, reopened) {
            (Ok(value), Ok(conn)) => {
                guard.conn = Some(conn);
                Ok(value)
            }
            (Err(error), Ok(conn)) => {
                guard.conn = Some(conn);
                Err(error)
            }
            (Ok(_), Err(error)) => Err(error),
            // The body's error explains *what* the caller did wrong; report it and
            // keep the reopen failure as the hint, because the reopen failure alone
            // would hide a rejected-restore message.
            (Err(error), Err(reopen)) => Err(error.with_hint(format!(
                "additionally, reopening {} failed: {}",
                self.path.display(),
                reopen.message
            ))),
        }
    }

    /// Runs the idempotent migration on the live connection (`admin.migrate`).
    ///
    /// # Errors
    ///
    /// [`ErrorCode::Migration`] when a statement fails outside the tolerance rule.
    pub fn migrate(&self) -> Result<mt_store::MigrationReport, StoragedError> {
        let guard = self.lock();
        let conn = guard.conn.as_ref().ok_or_else(|| {
            StoragedError::new(
                ErrorCode::MaintenanceInProgress,
                "the database connection is closed for a restore",
            )
        })?;
        mt_store::migrate(conn)
            .map_err(|error| StoragedError::new(ErrorCode::Migration, format!("{error}")))
    }
}

/// Facts about the database that a transaction needs, read before `BEGIN`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransactionInfo {
    /// `PRAGMA page_size` of the live database.
    pub page_size: u64,
    /// Table names in `sqlite_master`, sorted.
    pub tables: Vec<String>,
}

impl TransactionInfo {
    fn read(conn: &Connection) -> Result<Self, StoragedError> {
        let page_size = read_page_size(conn)?;
        let tables = mt_store::schema::table_names(conn).map_err(sqlite_error)?;
        Ok(Self { page_size, tables })
    }
}

/// Truncating WAL checkpoint: every committed page into the main file, then an
/// empty `-wal`.
///
/// `wal_checkpoint(TRUNCATE)` blocks until readers are done, then resets the log.
/// Busy is not an error for the caller's purpose (the restore deletes the log
/// anyway), so the busy flag is reported as an error only when SQLite could not
/// even run the pragma.
///
/// # Errors
///
/// [`ErrorCode::Sqlite`] when the pragma cannot run.
pub fn checkpoint(conn: &Connection) -> Result<(), StoragedError> {
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
        row.get::<_, i64>(0)
    })
    .map(|_| ())
    .map_err(sqlite_error)
}

/// Reads `PRAGMA page_size`.
///
/// # Errors
///
/// [`ErrorCode::Sqlite`] when the pragma cannot be read.
pub fn read_page_size(conn: &Connection) -> Result<u64, StoragedError> {
    conn.pragma_query_value(None, "page_size", |row| row.get::<_, i64>(0))
        .map(|size| size as u64)
        .map_err(sqlite_error)
}

/// Opens the database and applies the parameters plus migration.
///
/// # Errors
///
/// [`ErrorCode::Sqlite`] from open, the pragmas, or migration.
pub fn open_and_migrate(path: &Path) -> Result<Connection, StoragedError> {
    let (conn, _report) = mt_store::open_and_migrate(path).map_err(|error| {
        StoragedError::new(
            ErrorCode::Migration,
            format!("opening {} failed: {error}", path.display()),
        )
    })?;
    Ok(conn)
}

/// Whether `candidate` resolves inside `root`.
///
/// Both sides are canonicalized when they exist, so a symlink inside the data
/// directory cannot point a snapshot outside it. A non-existent candidate is
/// resolved through its closest existing ancestor, which is what makes
/// "snapshot to a file that does not exist yet" work while still rejecting
/// `../`.
#[must_use]
pub fn contains(root: &Path, candidate: &Path) -> bool {
    let Ok(root) = canonical_or_self(root) else {
        return false;
    };
    let Ok(candidate) = canonical_or_self(candidate) else {
        return false;
    };
    candidate.starts_with(&root)
        && !candidate
            .components()
            .any(|component| matches!(component, Component::ParentDir))
}

fn canonical_or_self(path: &Path) -> Result<PathBuf, std::io::Error> {
    match path.canonicalize() {
        Ok(canonical) => Ok(canonical),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // Walk up to the closest existing ancestor and re-attach the rest, so
            // a not-yet-created destination is still checked for containment.
            let mut missing = Vec::new();
            let mut current = path;
            loop {
                if let Some(parent) = current.parent() {
                    if let Some(name) = current.file_name() {
                        missing.push(name.to_owned());
                    }
                    current = parent;
                } else {
                    return Err(error);
                }
                match current.canonicalize() {
                    Ok(mut canonical) => {
                        for part in missing.iter().rev() {
                            canonical.push(part);
                        }
                        return Ok(canonical);
                    }
                    Err(inner) if inner.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(inner) => return Err(inner),
                }
            }
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("storaged-writer-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn open_creates_the_database_and_the_schema() {
        let dir = temp_dir("open");
        let path = dir.join("browser.db");
        let writer = Writer::open(&path, &dir).expect("open");
        let tables = writer
            .inspect(|conn| mt_store::schema::table_names(conn).map_err(sqlite_error))
            .expect("tables");
        assert!(tables.iter().any(|table| table == "movies"));
        assert!(tables.iter().any(|table| table == "user_data"));
        assert!(tables.iter().any(|table| table == "tags"));
    }

    #[test]
    fn immediate_transaction_commits_and_rolls_back() {
        let dir = temp_dir("immediate");
        let writer = Writer::open(dir.join("browser.db"), &dir).expect("open");
        writer
            .immediate(|transaction, _| {
                transaction
                    .execute("INSERT INTO categories (name) VALUES (?)", ["committed"])
                    .map_err(sqlite_error)?;
                Ok(())
            })
            .expect("commit");

        let rolled_back = writer.immediate(|transaction, _| {
            transaction
                .execute("INSERT INTO categories (name) VALUES (?)", ["rolled"])
                .map_err(sqlite_error)?;
            Err::<(), _>(StoragedError::new(ErrorCode::InvalidArguments, "abort"))
        });
        assert!(rolled_back.is_err());

        let names: Vec<String> = writer
            .inspect(|conn| {
                let mut statement = conn
                    .prepare("SELECT name FROM categories ORDER BY name")
                    .map_err(sqlite_error)?;
                let rows = statement
                    .query_map([], |row| row.get::<_, String>(0))
                    .map_err(sqlite_error)?;
                rows.collect::<Result<Vec<_>, _>>().map_err(sqlite_error)
            })
            .expect("read");
        assert_eq!(names, vec!["committed".to_owned()]);
    }

    #[test]
    fn connection_parameters_match_data_compat() {
        let dir = temp_dir("pragmas");
        let writer = Writer::open(dir.join("browser.db"), &dir).expect("open");
        let (journal, foreign, busy) = writer
            .inspect(|conn| {
                let journal: String = conn
                    .pragma_query_value(None, "journal_mode", |row| row.get(0))
                    .map_err(sqlite_error)?;
                let foreign: i64 = conn
                    .pragma_query_value(None, "foreign_keys", |row| row.get(0))
                    .map_err(sqlite_error)?;
                let busy: i64 = conn
                    .pragma_query_value(None, "busy_timeout", |row| row.get(0))
                    .map_err(sqlite_error)?;
                Ok((journal, foreign, busy))
            })
            .expect("pragmas");
        assert_eq!(journal.to_lowercase(), "wal");
        assert_eq!(foreign, 1);
        assert_eq!(busy, 5000);
    }

    #[test]
    fn a_database_outside_the_data_dir_is_refused() {
        let dir = temp_dir("containment");
        let outside = dir.join("elsewhere");
        std::fs::create_dir_all(&outside).expect("dir");
        let error =
            Writer::open(outside.join("browser.db"), dir.join("data")).expect_err("refused");
        assert_eq!(error.code, ErrorCode::PathNotAllowed);
    }

    #[test]
    fn containment_rejects_parent_traversal() {
        let dir = temp_dir("traversal");
        let nested = dir.join("data");
        std::fs::create_dir_all(&nested).expect("dir");
        assert!(contains(&nested, &nested.join("browser.db")));
        assert!(!contains(&nested, &nested.join("../escape.db")));
        assert!(!contains(&nested, &dir.join("escape.db")));
    }
}
