//! `admin.restore` (DIFF-007, DIFF-067, CCR-007).
//!
//! The candidate is verified on a private copy and then written into the live file as
//! one SQLite transaction, so readers in other processes never have to let go of it. The
//! old database waits in the undo image until the new one has proved usable; while that
//! image exists, the next start puts the old database back. For a damaged database the
//! image is a directory with its files as they were ([`damaged`]).

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

use rusqlite::Connection;
use serde_json::json;
use storage_api::{ErrorCode, RestoreReport, RestoreRequest, StoragedError};

use super::snapshot::write_image;
use super::{
    beside, candidate, copy_database, damaged, has_journal, integrity, open_read_only,
    remove_database, remove_file, sync_directory,
};
use crate::error::{io_error, sqlite_error};
use crate::log;
use crate::writer::{contains, Database, Writer};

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

pub(super) struct Files<'a> {
    pub live: &'a Path,
    pub candidate: PathBuf,
    pub saving: PathBuf,
    pub undo: PathBuf,
    kept: PathBuf,
}

/// Where the replaced database went.
#[derive(Default)]
struct Kept {
    healthy: Option<PathBuf>,
    damaged: Option<PathBuf>,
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
        if self.saving.is_dir() {
            return fs::remove_dir_all(&self.saving).map_err(io_error);
        }
        remove_database(&self.saving)
    }

    /// For a full disk: how much to free, with room for the copies and for the log.
    fn no_space(&self, source: &Path) -> StoragedError {
        let size = |path: &Path| fs::metadata(path).map_or(0, |found| found.len());
        let live = size(self.live) + size(&beside(self.live, "-wal"));
        let needed = (live + 2 * size(source)).div_ceil(1024 * 1024);
        StoragedError::new(
            ErrorCode::DiskFull,
            format!(
                "磁盘空间不足，放不下恢复前给原数据库的留底，没有恢复，原数据未改动。\
                 请清理出约 {needed} MB 空间后再试"
            ),
        )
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
    result.map_err(|error| match error.code {
        ErrorCode::DiskFull => files.no_space(&source),
        _ => error,
    })
}

fn replace(
    writer: &Writer,
    files: &Files<'_>,
    source: &Path,
    keep_backup: bool,
    reached: Reached<'_>,
) -> Result<RestoreReport, StoragedError> {
    let checked = candidate::prepare(source, &files.candidate, writer.page_size()?)?;
    reached(Step::Verified)?;
    let kept = writer.exclusively(|slot| {
        // The writer stays closed if anything here panics.
        let mut database = std::mem::replace(slot, Database::Closed);
        let outcome = swap(files, &mut database, keep_backup, reached);
        if files.settled() {
            if let Database::Open(live) = &database {
                // Frees the space of the log; a reader may hold it back until later.
                let _ = live.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
            }
            *slot = database;
            return outcome;
        }
        let cause = outcome.err().map_or_else(String::new, |e| e.message);
        Err(StoragedError::new(
            ErrorCode::Io,
            format!("the restore stopped halfway and is settled by the next start: {cause}"),
        ))
    })?;
    let shown = |path: PathBuf| path.display().to_string();
    Ok(RestoreReport {
        path: files.live.display().to_string(),
        verify: checked.verify,
        bytes: checked.bytes,
        backup_path: kept.healthy.map(shown),
        damaged_path: kept.damaged.map(shown),
        orphan_count: Some(checked.orphans),
    })
}

fn swap(
    files: &Files<'_>,
    database: &mut Database,
    keep_backup: bool,
    reached: Reached<'_>,
) -> Result<Kept, StoragedError> {
    if let Database::Open(live) = database {
        match save(files) {
            Err(error) if error.code == ErrorCode::DatabaseDamaged => {
                log::warn(
                    "the database to replace is damaged",
                    &[("error", json!(error.message))],
                );
            }
            saved => {
                return saved.and_then(|()| swap_healthy(files, live, keep_backup, reached));
            }
        }
    }
    remove_database(&files.saving)?;
    let kept = damaged::swap(files, database, reached)?;
    Ok(Kept {
        damaged: Some(kept),
        ..Kept::default()
    })
}

/// Copies the live database, unless it is damaged.
fn save(files: &Files<'_>) -> Result<(), StoragedError> {
    // For SQLite an empty file is a sound database without tables.
    if fs::metadata(files.live).map_err(io_error)?.len() == 0 {
        let message = "the database file is empty";
        return Err(StoragedError::new(ErrorCode::DatabaseDamaged, message));
    }
    write_image(files.live, &files.saving).map(|_| ())
}

fn swap_healthy(
    files: &Files<'_>,
    live: &mut Connection,
    keep_backup: bool,
    reached: Reached<'_>,
) -> Result<Kept, StoragedError> {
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
    Ok(Kept {
        healthy: keep_backup.then(|| files.kept.clone()),
        ..Kept::default()
    })
}

fn install(
    image: &Path,
    live: &mut Connection,
    between: &dyn Fn() -> Result<(), StoragedError>,
) -> Result<(), StoragedError> {
    copy_database(&open_read_only(image)?, live, PAGES_PER_STEP, between)
}

pub(super) fn usable(live: &Connection) -> Result<(), StoragedError> {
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
    if files.undo.is_dir() {
        return damaged::put_back(&files);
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
