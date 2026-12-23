//! Deciding which rows have lost their file (Python: `scanner.cleanup_deleted_files`).
//!
//! Deleting a row orphans its watch progress and favorites for good, because a later scan
//! creates a new id. A stale row does no harm, so every doubt is settled by keeping rows.

use std::io;

use mt_localmeta::{EntryKind, MediaFs};

use crate::offline::{is_not_found, sort_out, Verdict};
use crate::renames::Known;
use crate::walk::normalize;

pub(crate) const RATIO_GUARD_MIN_ROWS: usize = 20;
pub(crate) const MAX_REMOVAL_PERCENT: usize = 50;

/// The numbers a removal was based on, for the audit log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CleanupReport {
    pub rows: usize,
    pub missing: usize,
    pub scanned: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CleanupPlan {
    /// Every row still has its file.
    Nothing,
    /// The library looks unavailable; nothing may be removed.
    Skip { reason: String },
    Remove {
        ids: Vec<i64>,
        report: CleanupReport,
        /// Why other rows without a file stay.
        kept: Option<String>,
    },
}

/// Finds the rows whose files were deleted, unless the library looks unavailable.
///
/// `scanned` is the number of videos the scan just found.
pub(crate) fn plan_cleanup(fs: &dyn MediaFs, known: &Known, scanned: usize) -> CleanupPlan {
    if known.len() == 0 {
        return CleanupPlan::Nothing;
    }
    let skip = |reason: String| {
        tracing::warn!(
            "Scan cleanup skipped for {}: {reason}. {} existing records were \
             preserved — verify the mount, then rescan.",
            known.root,
            known.len()
        );
        CleanupPlan::Skip { reason }
    };
    if let Some(reason) = probe_media_root(fs, &known.root) {
        return skip(reason);
    }
    if scanned == 0 {
        return skip(
            "media root is reachable but no media files were found while the database still \
             has records"
                .to_owned(),
        );
    }
    let verdict = sort_out(fs, known);
    // Again, because the disk may have gone offline while the rows were checked.
    if let Some(reason) = probe_media_root(fs, &known.root) {
        return skip(reason);
    }
    if fs.stat(&known.root).ok().map(|stat| stat.id) != known.root_id {
        return skip("扫描期间媒体库所在的磁盘断开过，请重新扫描".to_owned());
    }
    let mass_loss = mass_loss(known, &verdict);
    let is_mass_loss = mass_loss.is_some();
    let reasons: Vec<_> = verdict.notice.into_iter().chain(mass_loss).collect();
    let reason = (!reasons.is_empty()).then(|| reasons.join(" "));
    if is_mass_loss || verdict.deleted.is_empty() {
        return reason.map_or(CleanupPlan::Nothing, skip);
    }
    if let Some(reason) = &reason {
        tracing::warn!("Scan cleanup for {}: {reason}", known.root);
    }
    let report = CleanupReport {
        rows: known.len(),
        missing: verdict.deleted.len(),
        scanned,
    };
    CleanupPlan::Remove {
        ids: verdict.deleted.iter().map(|row| row.id).collect(),
        report,
        kept: reason,
    }
}

/// Whether so many files are missing that a disk is more likely offline. Rows known to be on
/// such a disk do not count.
pub(crate) fn mass_loss(known: &Known, verdict: &Verdict<'_>) -> Option<String> {
    let last_ids = [known.recorded.last_id_before_loss, Some(i64::MAX)];
    last_ids.into_iter().flatten().find_map(|last_id| {
        let all = known.rows_up_to(last_id).count();
        let kept = verdict.kept.iter().filter(|id| **id <= last_id).count();
        let deleted = verdict.deleted.iter().filter(|row| row.id <= last_id);
        let (rows, deleted) = (all - kept, deleted.count());
        let is_mass_loss =
            all >= RATIO_GUARD_MIN_ROWS && deleted * 100 > rows * MAX_REMOVAL_PERCENT;
        is_mass_loss.then(|| {
            format!(
                "{deleted} of {rows} files disappeared at once (over {MAX_REMOVAL_PERCENT}%), \
                 which usually means a mount is partially unavailable"
            )
        })
    })
}

/// Why the library cannot be judged at all.
pub(crate) fn probe_media_root(fs: &dyn MediaFs, media_root: &str) -> Option<String> {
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
