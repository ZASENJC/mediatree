//! The single write connection.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError, TryLockError as MutexBusy};

use rusqlite::{Connection, Transaction, TransactionBehavior};
use storage_api::{ErrorCode, StoragedError};

use crate::error::{condition, io_error, sqlite_error};
use crate::log;

/// SQLite's default, which every version of MediaTree has used.
const PAGE_SIZE: u64 = 4096;

/// What the writer has in its hands.
#[derive(Debug)]
pub(crate) enum Database {
    Open(Connection),
    /// SQLite cannot read the file. Only a restore can do something with it.
    Damaged,
    /// After a restore that only the next start can settle.
    Closed,
}

impl Database {
    /// Opens and migrates the file at `path`. Damage is a result and not an error: a
    /// process that did not start could not take the restore either.
    pub(crate) fn open(path: &Path) -> Result<Self, StoragedError> {
        let opened = if lost_its_main_file(path) {
            Err(StoragedError::new(
                ErrorCode::DatabaseDamaged,
                "the database file is empty, but its log is not",
            ))
        } else {
            open_and_migrate(path)
        };
        match opened {
            Err(error) if error.code == ErrorCode::DatabaseDamaged => {
                log::warn(
                    "the database is damaged; only a restore can be run",
                    &[("error", serde_json::json!(error.message))],
                );
                Ok(Self::Damaged)
            }
            opened => opened.map(Self::Open),
        }
    }

    fn connection(&mut self) -> Result<&mut Connection, StoragedError> {
        match self {
            Self::Open(conn) => Ok(conn),
            Self::Damaged => Err(StoragedError::new(
                ErrorCode::DatabaseDamaged,
                "数据库已损坏，暂时无法使用，请在设置里用备份恢复",
            )),
            Self::Closed => Err(StoragedError::new(
                ErrorCode::MaintenanceInProgress,
                "an unfinished restore closed the database until the service restarts",
            )),
        }
    }
}

/// SQLite would start a new library here, and delete the log first.
fn lost_its_main_file(path: &Path) -> bool {
    let size = |path: &Path| std::fs::metadata(path).map(|found| found.len()).ok();
    size(path) == Some(0) && size(&crate::admin::beside(path, "-wal")).unwrap_or(0) > 0
}

/// The only writer of `data/browser.db`.
#[derive(Debug)]
pub struct Writer {
    path: PathBuf,
    data_dir: PathBuf,
    database: Mutex<Database>,
    /// Held for the life of the writer; the kernel drops it with the process.
    _lock: Option<File>,
}

impl Writer {
    /// Opens and migrates the database at `path`, inside `data_dir`. With a damaged one
    /// the writer still opens, for a restore ([`Self::is_damaged`]).
    ///
    /// # Errors
    ///
    /// [`ErrorCode::PathNotAllowed`] for a path outside `data_dir`, [`ErrorCode::Busy`]
    /// while another process has the database, [`ErrorCode::Migration`] when the schema
    /// cannot be brought up to date.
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
        crate::admin::finish_interrupted(&path)?;
        let database = Database::open(&path)?;
        Ok(Self {
            path,
            data_dir,
            database: Mutex::new(database),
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

    fn lock(&self) -> MutexGuard<'_, Database> {
        // A panic inside a command rolled its transaction back while unwinding, so the
        // connection is still usable.
        self.database.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether only the next start can settle an unfinished restore.
    #[must_use]
    pub fn needs_restart(&self) -> bool {
        self.now(|database| matches!(database, Database::Closed))
    }

    /// Whether the database cannot be read, so that only a restore can be run.
    #[must_use]
    pub fn is_damaged(&self) -> bool {
        self.now(|database| matches!(database, Database::Damaged))
    }

    /// Never waits: a running command means that the database is in use, so neither holds.
    fn now(&self, is: impl FnOnce(&Database) -> bool) -> bool {
        match self.database.try_lock() {
            Ok(database) => is(&database),
            Err(MutexBusy::Poisoned(poisoned)) => is(&poisoned.into_inner()),
            Err(MutexBusy::WouldBlock) => false,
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
            .connection()?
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
        body(self.lock().connection()?)
    }

    /// The page size a restored database must have.
    pub(crate) fn page_size(&self) -> Result<u64, StoragedError> {
        match self.inspect(read_page_size) {
            Err(error) if error.code == ErrorCode::DatabaseDamaged => Ok(PAGE_SIZE),
            size => size,
        }
    }

    /// Hands the database itself to a restore.
    pub(crate) fn exclusively<T>(
        &self,
        body: impl FnOnce(&mut Database) -> Result<T, StoragedError>,
    ) -> Result<T, StoragedError> {
        body(&mut self.lock())
    }

    /// Applies the schema migration.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::Migration`].
    pub fn migrate(&self) -> Result<mt_store::MigrationReport, StoragedError> {
        self.inspect(|conn| {
            mt_store::migrate(conn).map_err(|error| migration_error(&error, error.to_string()))
        })
    }
}

fn migration_error(error: &mt_store::MigrationError, message: String) -> StoragedError {
    let code = condition(&error.source).unwrap_or(ErrorCode::Migration);
    StoragedError::new(code, message)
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
/// [`ErrorCode::DatabaseDamaged`] when SQLite cannot read it, else [`ErrorCode::Migration`].
pub fn open_and_migrate(path: &Path) -> Result<Connection, StoragedError> {
    mt_store::open_and_migrate(path)
        .map(|(conn, _report)| conn)
        .map_err(|error| {
            let message = format!("opening {} failed: {error}", path.display());
            migration_error(&error, message)
        })
}

/// Whether `candidate` resolves inside `root`.
///
/// Links are resolved. A path that does not exist yet is resolved through its closest
/// existing ancestor.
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

    fn text(writer: &Writer, sql: &str) -> String {
        writer
            .inspect(|conn| {
                conn.query_row(sql, [], |row| row.get(0))
                    .map_err(sqlite_error)
            })
            .unwrap()
    }

    #[test]
    fn a_failed_transaction_leaves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let writer = Writer::open(dir.path().join("browser.db"), dir.path()).unwrap();
        let add = |name: &str, fail: bool| {
            writer.immediate(|tx| {
                tx.execute("INSERT INTO categories (name) VALUES (?)", [name])
                    .map_err(sqlite_error)?;
                if fail {
                    return Err(StoragedError::new(ErrorCode::InvalidArguments, "abort"));
                }
                Ok(())
            })
        };
        add("kept", false).unwrap();
        add("lost", true).unwrap_err();
        assert_eq!(
            text(&writer, "SELECT group_concat(name) FROM categories"),
            "kept"
        );
    }

    #[test]
    fn the_connection_matches_python() {
        let dir = tempfile::tempdir().unwrap();
        let writer = Writer::open(dir.path().join("browser.db"), dir.path()).unwrap();
        let settings = "SELECT json_array(journal_mode, foreign_keys, timeout)
                        FROM pragma_journal_mode, pragma_foreign_keys, pragma_busy_timeout";
        assert_eq!(text(&writer, settings), r#"["wal",1,5000]"#);
    }

    /// D12: two writers would each hand out leases for the same library.
    #[test]
    fn a_second_writer_does_not_start() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("browser.db");
        let first = Writer::open(&path, dir.path()).unwrap();
        let second = Writer::open(&path, dir.path()).unwrap_err();
        assert_eq!(second.code, ErrorCode::Busy);
        drop(first);
        Writer::open(&path, dir.path()).unwrap();
    }

    #[test]
    fn only_the_data_directory_is_used() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir(&data).unwrap();
        let outside = Writer::open(dir.path().join("browser.db"), &data).unwrap_err();
        assert_eq!(outside.code, ErrorCode::PathNotAllowed);
        assert!(contains(&data, &data.join("new/browser.db")));
        assert!(!contains(&data, &data.join("../browser.db")));
        std::os::unix::fs::symlink(dir.path(), data.join("out")).unwrap();
        assert!(!contains(&data, &data.join("out/browser.db")));
    }
}
