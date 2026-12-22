//! Deciding which rows have lost their file (Python: `scanner.cleanup_deleted_files`).
//!
//! Deleting a row orphans its watch progress and favorites for good, because a later scan
//! creates a new id. A stale row does no harm, so every doubt is settled by keeping rows.

use std::io;

use mt_localmeta::{EntryKind, MediaFs};
use serde::Serialize;

use crate::walk::normalize;

const RATIO_GUARD_MIN_ROWS: usize = 20;
const MAX_REMOVAL_PERCENT: usize = 50;

/// A stored movie.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoviePath {
    pub id: i64,
    pub path: String,
}

/// The numbers a removal was based on, for the audit log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct CleanupReport {
    pub rows: usize,
    pub missing: usize,
    pub scanned: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CleanupPlan {
    /// Every row still has its file.
    Nothing,
    /// The library looks unavailable; nothing may be removed.
    Skip { reason: String },
    Remove {
        ids: Vec<i64>,
        report: CleanupReport,
    },
}

/// Finds the rows of one library whose files are gone, unless the library looks unavailable.
///
/// `scanned` is the number of videos the scan just found.
#[must_use]
pub fn plan_cleanup(
    fs: &dyn MediaFs,
    media_root: &str,
    rows: &[MoviePath],
    scanned: usize,
) -> CleanupPlan {
    if rows.is_empty() {
        return CleanupPlan::Nothing;
    }
    let skip = |reason: String| {
        tracing::warn!(
            "Scan cleanup skipped for {media_root}: {reason}. {} existing records were \
             preserved — verify the mount, then rescan.",
            rows.len()
        );
        CleanupPlan::Skip { reason }
    };
    if let Some(reason) = probe_media_root(fs, media_root) {
        return skip(reason);
    }
    if scanned == 0 {
        return skip(
            "media root is reachable but no media files were found while the database still \
             has records"
                .to_owned(),
        );
    }
    let ids: Vec<_> = rows
        .iter()
        .filter(|row| is_gone(fs, &row.path))
        .map(|row| row.id)
        .collect();
    if ids.is_empty() {
        return CleanupPlan::Nothing;
    }
    if rows.len() >= RATIO_GUARD_MIN_ROWS && ids.len() * 100 > rows.len() * MAX_REMOVAL_PERCENT {
        return skip(format!(
            "{} of {} files disappeared at once (over {MAX_REMOVAL_PERCENT}%), which usually \
             means a mount is partially unavailable",
            ids.len(),
            rows.len()
        ));
    }
    let report = CleanupReport {
        rows: rows.len(),
        missing: ids.len(),
        scanned,
    };
    CleanupPlan::Remove { ids, report }
}

fn probe_media_root(fs: &dyn MediaFs, media_root: &str) -> Option<String> {
    let root = normalize(media_root);
    match fs.stat(&root) {
        Ok(stat) if stat.kind == EntryKind::Dir => None,
        Ok(_) => Some("media root is not a directory".to_owned()),
        Err(error) if is_not_found(&error) => {
            Some("media root is missing (mount unavailable?)".to_owned())
        }
        Err(error) => Some(format!(
            "media root is unreadable ({})",
            python_error(&error, &root)
        )),
    }
}

/// Only a definite "no such file" counts; an unreadable path proves nothing.
fn is_gone(fs: &dyn MediaFs, path: &str) -> bool {
    fs.stat(path).is_err_and(|error| is_not_found(&error))
}

fn is_not_found(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

/// `str(OSError)`: `[Errno 13] Permission denied: '/media'`.
fn python_error(error: &io::Error, path: &str) -> String {
    let message = error.to_string();
    let Some(code) = error.raw_os_error() else {
        return message;
    };
    let text = message
        .strip_suffix(&format!(" (os error {code})"))
        .unwrap_or(&message);
    format!("[Errno {code}] {text}: '{path}'")
}
