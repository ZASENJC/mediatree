//! Restoring over a database that SQLite cannot read.
//!
//! Neither its undo copy nor the new content can go through SQLite here, so whole files are
//! copied, and the undo copy is what makes the change atomic: while it exists, the next start
//! puts every byte back. The live files are written over and never replaced or unlinked,
//! because other processes keep them open.

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, Write};
use std::path::{Path, PathBuf};

use rusqlite::config::DbConfig;
use rusqlite::Connection;
use serde_json::json;
use storage_api::{ErrorCode, StoragedError, DAMAGED_SUFFIX};

use super::restore::{usable, Files, Reached, Step};
use super::{beside, sync_directory};
use crate::error::{io_error, sqlite_error};
use crate::log;
use crate::writer::{open_and_migrate, Database};

type Result<T> = std::result::Result<T, StoragedError>;

/// The database and what SQLite keeps beside it.
const FILES: [&str; 4] = ["", "-wal", "-journal", "-shm"];
const CHUNK: u64 = 1024 * 1024;
/// Both copies of the header of the `-shm` file (`WalIndexHdr` in SQLite's `wal.c`).
const SHM_HEADERS: [u8; 96] = [0; 96];

/// Replaces the live files with the candidate and returns where the old ones are kept.
/// On failure the old files are back, unless `files.undo` still exists.
pub(super) fn swap(
    files: &Files<'_>,
    database: &mut Database,
    reached: Reached<'_>,
) -> Result<PathBuf> {
    enter_wal_mode(&files.candidate)?;
    // Closing a file drops this process's locks on it, so SQLite has to let go first.
    release(std::mem::replace(database, Database::Closed));
    let outcome = save(files)
        .and_then(|()| install(files, reached))
        .and_then(|conn| {
            let kept = commit(files, &conn)?;
            Ok((conn, kept))
        });
    match outcome {
        Ok((conn, kept)) => {
            *database = Database::Open(conn);
            // Nothing can be taken back any more; only a test looks at this step.
            let _ = reached(Step::Committed);
            Ok(kept)
        }
        Err(error) => {
            if files.undo.try_exists().unwrap_or(true) {
                put_back(files)?;
            }
            *database = Database::open(files.live)?;
            Err(error)
        }
    }
}

/// The new file has to be in the journal mode in which others have the old one open.
fn enter_wal_mode(candidate: &Path) -> Result<()> {
    let conn = Connection::open(candidate).map_err(sqlite_error)?;
    mt_store::configure_connection(&conn).map_err(sqlite_error)?;
    conn.close().map_err(|(_, error)| sqlite_error(error))
}

/// Closes the connection without the usual clean-up, which would change the damaged files.
fn release(database: Database) {
    if let Database::Open(conn) = database {
        let _ = conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true);
    }
}

/// Copies the live files as they are into the directory `files.undo`.
fn save(files: &Files<'_>) -> Result<()> {
    fs::create_dir(&files.saving).map_err(io_error)?;
    for suffix in FILES {
        let copy = member(&files.saving, suffix);
        match fs::copy(beside(files.live, suffix), &copy) {
            Err(error) if error.kind() == ErrorKind::NotFound && !suffix.is_empty() => {}
            copied => copied
                .and_then(|_| File::open(&copy)?.sync_all())
                .map_err(io_error)?,
        }
    }
    sync_directory(&member(&files.saving, ""))?;
    fs::rename(&files.saving, &files.undo).map_err(io_error)?;
    sync_directory(files.live)
}

fn member(directory: &Path, suffix: &str) -> PathBuf {
    beside(&directory.join("browser.db"), suffix)
}

fn install(files: &Files<'_>, reached: Reached<'_>) -> Result<Connection> {
    reached(Step::Saved)?;
    let new = |suffix: &str| suffix.is_empty().then(|| files.candidate.clone());
    write_over(files.live, &new, &|| reached(Step::Copying))?;
    let conn = open_and_migrate(files.live)?;
    refresh_readers(&conn).map_err(sqlite_error)?;
    usable(&conn)?;
    reached(Step::Replaced)?;
    Ok(conn)
}

/// Any commit will do: it tells the other processes to drop the pages they remember.
fn refresh_readers(conn: &Connection) -> rusqlite::Result<()> {
    let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    conn.pragma_update(None, "user_version", version)
}

/// One rename both ends the undo and keeps the old files.
fn commit(files: &Files<'_>, conn: &Connection) -> Result<PathBuf> {
    let now: String = conn
        .query_row(
            "SELECT strftime('%Y%m%d_%H%M%S', 'now', 'localtime')",
            [],
            |row| row.get(0),
        )
        .map_err(sqlite_error)?;
    let first = beside(files.live, &format!("{DAMAGED_SUFFIX}{now}"));
    let mut kept = first.clone();
    let mut number = 1;
    while kept.try_exists().map_err(io_error)? {
        number += 1;
        kept = beside(&first, &format!("_{number}"));
    }
    fs::rename(&files.undo, &kept).map_err(io_error)?;
    Ok(kept)
}

/// Puts the files in `files.undo` back in place and removes the copy.
pub(super) fn put_back(files: &Files<'_>) -> Result<()> {
    let main = member(&files.undo, "");
    if !main.try_exists().map_err(io_error)? {
        return Err(StoragedError::new(
            ErrorCode::Io,
            format!("{} is missing", main.display()),
        ));
    }
    let old = |suffix: &str| Some(member(&files.undo, suffix));
    write_over(files.live, &old, &|| Ok(()))?;
    // Renamed first: a copy that is only half removed must not pass for a complete one.
    fs::rename(&files.undo, &files.saving).map_err(io_error)?;
    sync_directory(files.live)?;
    fs::remove_dir_all(&files.saving).map_err(io_error)?;
    log::warn(
        "the damaged database is back in place",
        &[("database", json!(files.live))],
    );
    Ok(())
}

/// Gives the live files the content of `source(suffix)`. A file without a source becomes
/// empty, which SQLite treats like a missing one.
fn write_over(
    live: &Path,
    source: &dyn Fn(&str) -> Option<PathBuf>,
    between: &dyn Fn() -> Result<()>,
) -> Result<()> {
    for suffix in ["", "-wal", "-journal"] {
        let from = match source(suffix).map(File::open).transpose() {
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            opened => opened.map_err(io_error)?,
        };
        write_file(from, &beside(live, suffix), between)?;
    }
    // Without a valid header SQLite builds this file again from the log. It must not get
    // shorter: other processes have it mapped.
    match OpenOptions::new().write(true).open(beside(live, "-shm")) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        shm => shm
            .and_then(|mut shm| shm.write_all(&SHM_HEADERS))
            .map_err(io_error),
    }
}

fn write_file(from: Option<File>, to: &Path, between: &dyn Fn() -> Result<()>) -> Result<()> {
    if from.is_none() && !to.try_exists().map_err(io_error)? {
        return Ok(());
    }
    let mut to = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(to)
        .map_err(io_error)?;
    if let Some(mut from) = from {
        while io::copy(&mut (&mut from).take(CHUNK), &mut to).map_err(io_error)? > 0 {
            between()?;
        }
    }
    to.stream_position()
        .and_then(|end| to.set_len(end))
        .and_then(|()| to.sync_all())
        .map_err(io_error)
}
