//! `admin.snapshot`: a copy of the committed state, including the write-ahead log
//! (DIFF-002), inside `<data_dir>/backups` (CCR-007).

use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use rusqlite::Connection;
use storage_api::{CountSummary, ErrorCode, SnapshotReport, SnapshotRequest, StoragedError};

use super::{
    beside, copy_database, integrity, open_image, open_read_only, remove_database, seal,
    sync_directory,
};
use crate::error::{io_error, sqlite_error};
use crate::writer::{contains, Writer};

const SUFFIXES: [&str; 4] = ["db", "sqlite", "sqlite3", "tmp"];

/// Writes the snapshot next to its destination and moves it there once it is verified.
///
/// # Errors
///
/// [`ErrorCode::PathNotAllowed`] or [`ErrorCode::InvalidArguments`] for the destination,
/// otherwise whatever stopped the copy. An existing backup is unchanged then.
pub(crate) fn snapshot(
    writer: &Writer,
    request: &SnapshotRequest,
) -> Result<SnapshotReport, StoragedError> {
    let dest = destination(writer, &request.dest)?;
    if !request.overwrite && dest.exists() {
        return Err(already_exists());
    }
    let partial = beside(&dest, ".partial");
    remove_database(&partial)?;
    let written = write_image(writer.path(), &partial).and_then(|report| {
        publish(&partial, &dest, request.overwrite)?;
        Ok(SnapshotReport {
            path: dest.display().to_string(),
            ..report
        })
    });
    if written.is_err() {
        let _ = remove_database(&partial);
    }
    written
}

/// Copies the database at `live` into the new file `image`, verified and on disk.
pub(super) fn write_image(live: &Path, image: &Path) -> Result<SnapshotReport, StoragedError> {
    let mut copy = Connection::open(image).map_err(sqlite_error)?;
    copy_database(&open_read_only(live)?, &mut copy, -1, &|| Ok(()))?;
    seal(copy)?;
    let permissions = fs::metadata(live).map_err(io_error)?.permissions();
    fs::set_permissions(image, permissions).map_err(io_error)?;
    let report = verify(image)?;
    File::open(image)
        .and_then(|file| file.sync_all())
        .map_err(io_error)?;
    Ok(report)
}

fn verify(image: &Path) -> Result<SnapshotReport, StoragedError> {
    let conn = open_image(image)?;
    let integrity_check = integrity(&conn)?;
    if integrity_check != "ok" {
        return Err(StoragedError::new(
            ErrorCode::DatabaseDamaged,
            format!("the snapshot is damaged: {integrity_check}"),
        ));
    }
    let number = |sql: &str| {
        conn.query_row(sql, [], |row| row.get::<_, i64>(0).map(i64::unsigned_abs))
            .map_err(sqlite_error)
    };
    Ok(SnapshotReport {
        path: image.display().to_string(),
        bytes: fs::metadata(image).map_err(io_error)?.len(),
        pages: number("PRAGMA page_count")?,
        page_size: number("PRAGMA page_size")?,
        integrity_check,
        counts: CountSummary {
            movies: number("SELECT COUNT(*) FROM movies")?,
            categories: number("SELECT COUNT(*) FROM categories")?,
            user_data: number("SELECT COUNT(*) FROM user_data")?,
            tags: number("SELECT COUNT(*) FROM tags")?,
        },
    })
}

fn publish(image: &Path, dest: &Path, overwrite: bool) -> Result<(), StoragedError> {
    if !overwrite {
        // Claims the name, so that a file created meanwhile is not replaced.
        File::create_new(dest).map_err(|error| match error.kind() {
            ErrorKind::AlreadyExists => already_exists(),
            _ => io_error(error),
        })?;
    }
    if let Err(error) = fs::rename(image, dest) {
        if !overwrite {
            let _ = fs::remove_file(dest);
        }
        return Err(io_error(error));
    }
    sync_directory(dest)
}

/// Resolves links first, so that neither `..` nor a linked directory leads out of
/// `backups` or back to the live database.
fn destination(writer: &Writer, raw: &str) -> Result<PathBuf, StoragedError> {
    let refused = |reason: &str| {
        let message = format!("snapshot destination {raw:?} {reason}");
        StoragedError::new(ErrorCode::PathNotAllowed, message)
    };
    let path = writer.data_dir().join(raw);
    let known = path.extension().is_some_and(|suffix| {
        SUFFIXES
            .iter()
            .any(|known| suffix.eq_ignore_ascii_case(known))
    });
    if !known {
        return Err(StoragedError::new(
            ErrorCode::InvalidArguments,
            format!("a snapshot must be named like one of {SUFFIXES:?}"),
        ));
    }
    let backups = writer.data_dir().join("backups");
    fs::create_dir_all(&backups).map_err(io_error)?;
    let escapes = path.components().any(|part| part == Component::ParentDir);
    if escapes || !contains(&backups, &path) {
        return Err(refused("is outside the backups directory"));
    }
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(refused("is not a file"));
    };
    fs::create_dir_all(parent).map_err(io_error)?;
    if contains(&backups, writer.path()) {
        return Err(refused("shares its directory with the live database"));
    }
    let dest = parent.canonicalize().map_err(io_error)?.join(name);
    if fs::symlink_metadata(&dest).is_ok_and(|found| !found.is_file()) {
        return Err(refused("is not a regular file"));
    }
    // SQLite would apply a leftover log to the new file.
    if super::has_journal(&dest) {
        return Err(refused("still has a journal beside it"));
    }
    Ok(dest)
}

fn already_exists() -> StoragedError {
    StoragedError::new(
        ErrorCode::InvalidArguments,
        "the snapshot destination already exists; pass overwrite to replace it",
    )
}
