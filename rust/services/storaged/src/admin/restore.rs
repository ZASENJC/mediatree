//! `admin.restore` (DIFF-007, DIFF-067, CCR-007).
//!
//! The candidate is verified on a private copy and then written into the live file as
//! one SQLite transaction, so readers in other processes never have to let go of it. The
//! old database waits in the undo image until the new one has proved usable; while that
//! image exists, the next start puts the old database back.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

use rusqlite::Connection;
use serde_json::json;
use storage_api::{ErrorCode, RestoreReport, RestoreRequest, StoragedError};

use super::snapshot::write_image;
use super::{
    beside, candidate, copy_database, has_journal, integrity, open_read_only, remove_database,
    remove_file, sync_directory,
};
use crate::error::{io_error, sqlite_error};
use crate::log;
use crate::writer::{contains, read_page_size, Writer};

const SUFFIXES: [&str; 3] = ["db", "sqlite", "sqlite3"];
const PAGES_PER_STEP: i32 = 256;

/// Where a restore can be interrupted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    /// The candidate passed; nothing else has happened.
    Verified,
    /// The undo image is in place.
    Saved,
    /// Part of the candidate is copied.
    Copying,
    /// The candidate is committed to the live file.
    Replaced,
    /// The undo image is gone.
    Committed,
}

/// Called at each step; an error there counts as a failure of the step.
pub(crate) type Reached<'a> = &'a dyn Fn(Step) -> Result<(), StoragedError>;

struct Files<'a> {
    live: &'a Path,
    candidate: PathBuf,
    saving: PathBuf,
    undo: PathBuf,
    kept: PathBuf,
}

impl<'a> Files<'a> {
    fn of(live: &'a Path) -> Self {
        Self {
            live,
            candidate: beside(live, ".restore-candidate"),
            saving: beside(live, ".restore-saving"),
            undo: beside(live, ".restore-undo"),
            kept: beside(live, ".pre-restore"),
        }
    }

    fn clear_scratch(&self) -> Result<(), StoragedError> {
        remove_database(&self.candidate)?;
        remove_database(&self.saving)
    }

    /// Whether the undo image is gone for good. Later writes would be lost with the next
    /// start otherwise.
    fn settled(&self) -> bool {
        matches!(self.undo.try_exists(), Ok(false)) && sync_directory(self.live).is_ok()
    }
}

/// Replaces the live database.
///
/// # Errors
///
/// [`ErrorCode::RestoreRejected`] for a source that cannot serve, or whatever stopped
/// the restore. The old database is back then, unless the message says that a restart
/// has to finish it; the writer stays closed until that restart.
pub(crate) fn restore(
    writer: &Writer,
    request: &RestoreRequest,
    reached: Reached<'_>,
) -> Result<RestoreReport, StoragedError> {
    let source = source(writer, &request.src)?;
    let files = Files::of(writer.path());
    files.clear_scratch()?;
    let result = replace(writer, &files, &source, request.keep_backup, reached);
    let _ = files.clear_scratch();
    result
}

fn replace(
    writer: &Writer,
    files: &Files<'_>,
    source: &Path,
    keep_backup: bool,
    reached: Reached<'_>,
) -> Result<RestoreReport, StoragedError> {
    let page_size = writer.inspect(read_page_size)?;
    let checked = candidate::prepare(source, &files.candidate, page_size)?;
    reached(Step::Verified)?;
    writer.exclusively(|slot| {
        let mut live = slot.take().ok_or_else(crate::writer::closed)?;
        let outcome = swap(files, &mut live, keep_backup, reached);
        if files.settled() {
            // Frees the space of the log; a reader may hold it back until later.
            let _ = live.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
            *slot = Some(live);
            return outcome;
        }
        let cause = outcome.err().map_or_else(String::new, |e| e.message);
        Err(StoragedError::new(
            ErrorCode::Io,
            format!("the restore stopped halfway and is settled by the next start: {cause}"),
        ))
    })?;
    Ok(RestoreReport {
        path: files.live.display().to_string(),
        verify: checked.verify,
        bytes: checked.bytes,
        backup_path: keep_backup.then(|| files.kept.display().to_string()),
        orphan_count: Some(checked.orphans),
    })
}

fn swap(
    files: &Files<'_>,
    live: &mut Connection,
    keep_backup: bool,
    reached: Reached<'_>,
) -> Result<(), StoragedError> {
    write_image(files.live, &files.saving)?;
    fs::rename(&files.saving, &files.undo).map_err(io_error)?;
    let installed = sync_directory(files.live)
        .and_then(|()| reached(Step::Saved))
        .and_then(|()| install(&files.candidate, live, &|| reached(Step::Copying)));
    if let Err(error) = installed {
        // SQLite rolled the copy back, so the live file never changed.
        remove_file(&files.undo)?;
        return Err(error);
    }
    if let Err(error) = usable(live).and_then(|()| reached(Step::Replaced)) {
        install(&files.undo, live, &|| Ok(()))?;
        remove_file(&files.undo)?;
        return Err(error);
    }
    // The commit: one rename both ends the undo and keeps the old database.
    if keep_backup {
        fs::rename(&files.undo, &files.kept).map_err(io_error)?;
    } else {
        remove_file(&files.undo)?;
    }
    // Nothing can be taken back any more; only a test looks at this step.
    let _ = reached(Step::Committed);
    Ok(())
}

fn install(
    image: &Path,
    live: &mut Connection,
    between: &dyn Fn() -> Result<(), StoragedError>,
) -> Result<(), StoragedError> {
    copy_database(&open_read_only(image)?, live, PAGES_PER_STEP, between)
}

fn usable(live: &Connection) -> Result<(), StoragedError> {
    live.query_row("SELECT COUNT(*) FROM movies", [], |_| Ok(()))
        .and_then(|()| live.execute_batch("BEGIN IMMEDIATE; ROLLBACK"))
        .map_err(sqlite_error)
}

/// Undoes a restore that a crash interrupted, before anything else opens the database.
///
/// # Errors
///
/// Whatever keeps the old database from coming back. Nothing may be written then.
pub(crate) fn finish_interrupted(live: &Path) -> Result<(), StoragedError> {
    let files = Files::of(live);
    files.clear_scratch()?;
    if !files.undo.try_exists().map_err(io_error)? {
        return Ok(());
    }
    let found = integrity(&open_read_only(&files.undo)?)?;
    if found != "ok" {
        return Err(StoragedError::new(
            ErrorCode::Io,
            format!("{} is damaged: {found}", files.undo.display()),
        ));
    }
    let mut conn = Connection::open(live).map_err(sqlite_error)?;
    mt_store::migrate::configure_connection(&conn).map_err(sqlite_error)?;
    install(&files.undo, &mut conn, &|| Ok(()))?;
    conn.close().map_err(|(_, error)| sqlite_error(error))?;
    remove_file(&files.undo)?;
    sync_directory(live)?;
    log::warn(
        "an interrupted restore was undone",
        &[("database", json!(live))],
    );
    Ok(())
}

fn source(writer: &Writer, raw: &str) -> Result<PathBuf, StoragedError> {
    let invalid = |reason: &str| {
        let message = format!("restore source {raw:?} {reason}");
        StoragedError::new(ErrorCode::InvalidArguments, message)
    };
    let path = writer.data_dir().join(raw);
    let known = path.extension().is_some_and(|suffix| {
        SUFFIXES
            .iter()
            .any(|known| suffix.eq_ignore_ascii_case(known))
    });
    if !known {
        return Err(invalid("is not named like a database"));
    }
    let escapes = path.components().any(|part| part == Component::ParentDir);
    if escapes || !contains(writer.data_dir(), &path) {
        return Err(StoragedError::new(
            ErrorCode::PathNotAllowed,
            format!("restore source {raw:?} is outside the data directory"),
        ));
    }
    let path = path.canonicalize().map_err(|_| invalid("does not exist"))?;
    let found = fs::metadata(&path).map_err(io_error)?;
    let live = fs::metadata(writer.path()).map_err(io_error)?;
    if !found.is_file() || (found.dev(), found.ino()) == (live.dev(), live.ino()) {
        return Err(invalid("is not a separate database file"));
    }
    if has_journal(&path) {
        return Err(StoragedError::new(
            ErrorCode::RestoreRejected,
            "the restore source has changes in a journal beside it; use a finished backup",
        ));
    }
    Ok(path)
}
