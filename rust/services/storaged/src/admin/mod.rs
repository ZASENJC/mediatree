//! `admin.snapshot` and `admin.restore`.

mod candidate;
mod damaged;
#[cfg(test)]
mod damaged_tests;
mod restore;
#[cfg(test)]
mod restore_tests;
mod snapshot;

use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use rusqlite::backup::{Backup, StepResult};
use rusqlite::{Connection, OpenFlags};
use storage_api::{ErrorCode, StoragedError};

use crate::error::{io_error, sqlite_error};

pub(crate) use restore::{finish_interrupted, restore, Reached};
pub(crate) use snapshot::snapshot;

/// Replaces the content of `to` with `from` in one transaction of `to`: until the last
/// step returns, other connections and a restart still see the old content.
fn copy_database(
    from: &Connection,
    to: &mut Connection,
    pages_per_step: i32,
    between: &dyn Fn() -> Result<(), StoragedError>,
) -> Result<(), StoragedError> {
    let copy = Backup::new(from, to).map_err(sqlite_error)?;
    loop {
        match copy.step(pages_per_step).map_err(sqlite_error)? {
            StepResult::Done => return Ok(()),
            StepResult::More => between()?,
            _ => {
                return Err(StoragedError::new(
                    ErrorCode::Busy,
                    "the database is locked by another process",
                ))
            }
        }
    }
}

fn open_read_only(path: &Path) -> Result<Connection, StoragedError> {
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(sqlite_error)
}

/// Leaves everything in the main file, so that it can be moved on its own.
fn seal(conn: Connection) -> Result<(), StoragedError> {
    let mode: String = conn
        .query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))
        .map_err(sqlite_error)?;
    if mode != "delete" {
        return Err(StoragedError::new(
            ErrorCode::Sqlite,
            format!("the copy stayed in {mode} mode"),
        ));
    }
    conn.close().map_err(|(_, error)| sqlite_error(error))
}

/// The lines of `integrity_check`; a healthy database has the single line `ok`.
fn integrity(conn: &Connection) -> Result<String, StoragedError> {
    let mut statement = conn
        .prepare("PRAGMA integrity_check")
        .map_err(sqlite_error)?;
    let lines = statement
        .query_map([], |row| row.get::<_, String>(0))
        .and_then(Iterator::collect::<rusqlite::Result<Vec<_>>>)
        .map_err(sqlite_error)?;
    Ok(lines.join("\n"))
}

/// `browser.db` and `-wal` make `browser.db-wal`.
pub(crate) fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

fn remove_file(path: &Path) -> Result<(), StoragedError> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(io_error(error)),
        _ => Ok(()),
    }
}

/// Removes a scratch database and whatever SQLite left beside it.
fn remove_database(path: &Path) -> Result<(), StoragedError> {
    for suffix in ["-journal", "-wal", "-shm", ""] {
        remove_file(&beside(path, suffix))?;
    }
    Ok(())
}

/// Whether SQLite would read more than the main file when it opens `path`.
fn has_journal(path: &Path) -> bool {
    ["-wal", "-journal"]
        .iter()
        .any(|suffix| fs::metadata(beside(path, suffix)).is_ok_and(|found| found.len() > 0))
}

/// Makes the renames and removals in the directory of `path` durable.
pub(crate) fn sync_directory(path: &Path) -> Result<(), StoragedError> {
    let directory = path.parent().unwrap_or(Path::new("."));
    match File::open(directory).and_then(|directory| directory.sync_all()) {
        // Some network and desktop mounts cannot sync a directory at all.
        Err(error)
            if !matches!(
                error.kind(),
                ErrorKind::InvalidInput | ErrorKind::Unsupported
            ) =>
        {
            Err(io_error(error))
        }
        _ => Ok(()),
    }
}
