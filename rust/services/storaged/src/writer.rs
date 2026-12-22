//! The single write connection.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError, TryLockError as MutexBusy};

use rusqlite::{Connection, Transaction, TransactionBehavior};
use storage_api::{ErrorCode, StoragedError};

use crate::error::{io_error, sqlite_error};
use crate::log;

/// The only writer of `data/browser.db`.
#[derive(Debug)]
pub struct Writer {
    path: PathBuf,
    data_dir: PathBuf,
    /// `None` only while a restore replaces the file, or after reopening it failed.
    conn: Mutex<Option<Connection>>,
    /// Held for the life of the writer; the kernel drops it with the process.
    _lock: Option<File>,
}

impl Writer {
    /// Opens and migrates the database at `path`, inside `data_dir`.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::PathNotAllowed`] for a path outside `data_dir`, [`ErrorCode::Busy`]
    /// while another process has the database, [`ErrorCode::Migration`] when it cannot be
    /// opened.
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
        let lock = lock_database(&path)?;
        let conn = open_and_migrate(&path)?;
        Ok(Self {
            path,
            data_dir,
            conn: Mutex::new(Some(conn)),
            _lock: lock,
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

    fn lock(&self) -> MutexGuard<'_, Option<Connection>> {
        // A panic inside a command rolled its transaction back while unwinding, so the
        // connection is still usable.
        self.conn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the database is open. Never waits: a running command means it is.
    #[must_use]
    pub fn is_open(&self) -> bool {
        match self.conn.try_lock() {
            Ok(conn) => conn.is_some(),
            Err(MutexBusy::Poisoned(poisoned)) => poisoned.into_inner().is_some(),
            Err(MutexBusy::WouldBlock) => true,
        }
    }

    /// Runs `body` in one `BEGIN IMMEDIATE` transaction, committing on `Ok` and rolling
    /// back on `Err`. Taking the write lock up front rules out a failed lock upgrade
    /// after the body has already acted on what it read.
    ///
    /// # Errors
    ///
    /// Whatever `body` returns, or [`ErrorCode::Sqlite`] from `BEGIN` or `COMMIT`.
    pub fn immediate<T>(
        &self,
        body: impl FnOnce(&Transaction<'_>) -> Result<T, StoragedError>,
    ) -> Result<T, StoragedError> {
        let mut guard = self.lock();
        let transaction = guard
            .as_mut()
            .ok_or_else(closed)?
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sqlite_error)?;
        let value = body(&transaction)?;
        transaction.commit().map_err(sqlite_error)?;
        Ok(value)
    }

    /// Runs `body` on the connection outside any transaction.
    ///
    /// # Errors
    ///
    /// Whatever `body` returns.
    pub fn inspect<T>(
        &self,
        body: impl FnOnce(&Connection) -> Result<T, StoragedError>,
    ) -> Result<T, StoragedError> {
        body(self.lock().as_ref().ok_or_else(closed)?)
    }

    /// Runs `body` while the database file has no connection, then reopens it.
    ///
    /// # Errors
    ///
    /// Whatever `body` returns, or the failure to reopen.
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
        if let Some(conn) = guard.as_ref() {
            if let Err(error) = checkpoint(conn) {
                // A checkpoint can be blocked by a reader. That is *not* fatal for
                // the restore — the `-wal` is deleted afterwards either way — but it
                // must be visible, because it means the preserved copy is missing
                // whatever the WAL still holds.
                log::warn(
                    "WAL checkpoint before restore did not complete; the pre-restore copy may lack \
                     the pages still in the write-ahead log",
                    &[("error", serde_json::json!(error.to_string()))],
                );
            }
        }
        // `take()` drops the connection when the local goes out of scope, which
        // releases the file handle.
        drop(guard.take());
        let result = body();
        // Reopen regardless of the outcome: a rejected restore must not leave the
        // service without a connection.
        let reopened = open_and_migrate(&self.path);
        match (result, reopened) {
            (Ok(value), Ok(conn)) => {
                *guard = Some(conn);
                Ok(value)
            }
            (Err(error), Ok(conn)) => {
                *guard = Some(conn);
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

    /// Applies the schema migration.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::Migration`].
    pub fn migrate(&self) -> Result<mt_store::MigrationReport, StoragedError> {
        self.inspect(|conn| {
            mt_store::migrate(conn)
                .map_err(|error| StoragedError::new(ErrorCode::Migration, error.to_string()))
        })
    }
}

fn closed() -> StoragedError {
    StoragedError::new(
        ErrorCode::MaintenanceInProgress,
        "the database is closed for a restore",
    )
}

/// Two writers would each keep their own lease table, so the second one must not start.
fn lock_database(path: &Path) -> Result<Option<File>, StoragedError> {
    let mut name = path.as_os_str().to_os_string();
    name.push(".lock");
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(PathBuf::from(name))
        .map_err(io_error)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Err(StoragedError::new(
            ErrorCode::Busy,
            format!("another process is writing {}", path.display()),
        )),
        Err(TryLockError::Error(error)) => {
            // Some network and desktop mounts have no file locks at all.
            log::warn(
                "the data directory does not support file locks",
                &[("error", serde_json::json!(error.to_string()))],
            );
            Ok(None)
        }
    }
}

/// Runs a truncating checkpoint.
///
/// # Errors
///
/// [`ErrorCode::Sqlite`].
pub fn checkpoint(conn: &Connection) -> Result<(), StoragedError> {
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
        row.get::<_, i64>(0)
    })
    .map(|_| ())
    .map_err(sqlite_error)
}

/// The database page size.
///
/// # Errors
///
/// [`ErrorCode::Sqlite`].
pub fn read_page_size(conn: &Connection) -> Result<u64, StoragedError> {
    conn.pragma_query_value(None, "page_size", |row| row.get::<_, i64>(0))
        .map(|size| size as u64)
        .map_err(sqlite_error)
}

/// Opens a database with the project's connection parameters and migrates it.
///
/// # Errors
///
/// [`ErrorCode::Migration`].
pub fn open_and_migrate(path: &Path) -> Result<Connection, StoragedError> {
    mt_store::open_and_migrate(path)
        .map(|(conn, _report)| conn)
        .map_err(|error| {
            StoragedError::new(
                ErrorCode::Migration,
                format!("opening {} failed: {error}", path.display()),
            )
        })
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
            .immediate(|transaction| {
                transaction
                    .execute("INSERT INTO categories (name) VALUES (?)", ["committed"])
                    .map_err(sqlite_error)?;
                Ok(())
            })
            .expect("commit");

        let rolled_back = writer.immediate(|transaction| {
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
