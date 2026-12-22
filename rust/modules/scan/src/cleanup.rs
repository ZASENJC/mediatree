//! Deciding which rows have lost their file (Python: `scanner.cleanup_deleted_files`).
//!
//! Deleting a row orphans its watch progress and favorites for good, because a later scan
//! creates a new id. A stale row does no harm, so every doubt is settled by keeping rows.

use std::collections::{BTreeMap, HashMap};
use std::io;

use mt_localmeta::{split_path, EntryKind, MediaFs};
use mt_store::queries::scan::KnownFile;

use crate::walk::normalize;

pub(crate) const RATIO_GUARD_MIN_ROWS: usize = 20;
pub(crate) const MAX_REMOVAL_PERCENT: usize = 50;
pub(crate) const OFFLINE_MIN_ROWS: usize = 20;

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

/// Decides which of the `missing` rows to remove from a library of `known` rows.
///
/// Files that have come back meanwhile are left out. `scanned` is the number of videos the
/// scan just found.
pub(crate) fn plan_cleanup(
    fs: &dyn MediaFs,
    media_root: &str,
    known: usize,
    missing: &[KnownFile],
    scanned: usize,
) -> CleanupPlan {
    if known == 0 {
        return CleanupPlan::Nothing;
    }
    let skip = |reason: String| {
        tracing::warn!(
            "Scan cleanup skipped for {media_root}: {reason}. {known} existing records were \
             preserved — verify the mount, then rescan."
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
    let gone = missing.iter().filter(|row| is_gone(fs, &row.path));
    let Offline { rest, kept, notice } = split_offline(fs, &normalize(media_root), gone);
    if let Some(notice) = &notice {
        tracing::warn!("Scan cleanup for {media_root}: {notice}");
    }
    let ids: Vec<_> = rest.iter().map(|row| row.id).collect();
    if ids.is_empty() {
        return notice.map_or(CleanupPlan::Nothing, |reason| CleanupPlan::Skip { reason });
    }
    let judged = known - kept;
    if known >= RATIO_GUARD_MIN_ROWS && ids.len() * 100 > judged * MAX_REMOVAL_PERCENT {
        let reason = format!(
            "{} of {judged} files disappeared at once (over {MAX_REMOVAL_PERCENT}%), which \
             usually means a mount is partially unavailable",
            ids.len(),
        );
        return skip(match notice {
            Some(notice) => format!("{notice} {reason}"),
            None => reason,
        });
    }
    let report = CleanupReport {
        rows: known,
        missing: ids.len(),
        scanned,
    };
    CleanupPlan::Remove {
        ids,
        report,
        kept: notice,
    }
}

/// Missing rows, without those whose disk seems to be offline.
struct Offline<'a> {
    rest: Vec<&'a KnownFile>,
    kept: usize,
    /// Tells the user about the kept rows.
    notice: Option<String>,
}

/// Sets aside the rows below an empty folder, which is what an offline mount looks like
/// (DIFF-110). An emptied folder looks the same, but only until it is deleted.
fn split_offline<'a>(
    fs: &dyn MediaFs,
    root: &str,
    gone: impl Iterator<Item = &'a KnownFile>,
) -> Offline<'a> {
    let mut nearest = HashMap::new();
    let mut by_folder: BTreeMap<Option<String>, Vec<&KnownFile>> = BTreeMap::new();
    for row in gone {
        let parent = split_path(&row.path).0;
        let folder = nearest
            .entry(parent)
            .or_insert_with(|| nearest_folder(fs, root, parent))
            .clone();
        by_folder.entry(folder).or_default().push(row);
    }
    let (mut rest, mut kept, mut folders) = (Vec::new(), 0, Vec::new());
    for (folder, rows) in by_folder {
        match folder {
            Some(folder) if rows.len() >= OFFLINE_MIN_ROWS && is_empty(fs, &folder) => {
                kept += rows.len();
                folders.push(folder);
            }
            _ => rest.extend(rows),
        }
    }
    rest.sort_unstable_by_key(|row| row.id);
    let notice = (!folders.is_empty()).then(|| offline_notice(&folders, kept));
    Offline { rest, kept, notice }
}

/// The closest folder above that still exists, unless that is the media root.
fn nearest_folder(fs: &dyn MediaFs, root: &str, mut folder: &str) -> Option<String> {
    while folder.len() > root.len() {
        if !is_gone(fs, folder) {
            return Some(folder.to_owned());
        }
        folder = split_path(folder).0;
    }
    None
}

fn is_empty(fs: &dyn MediaFs, folder: &str) -> bool {
    fs.read_dir(folder).is_ok_and(|entries| entries.is_empty())
}

fn offline_notice(folders: &[String], rows: usize) -> String {
    let named: Vec<_> = folders
        .iter()
        .take(3)
        .map(|name| format!("“{name}”"))
        .collect();
    let more = if folders.len() > named.len() {
        format!("等 {} 个文件夹", folders.len())
    } else {
        String::new()
    };
    format!(
        "{}{more}是空的，里面原有的 {rows} 条影片记录没有删除。如果是磁盘掉线，恢复后重新扫描即可；\
         如果确实清空了，请把空文件夹也删掉，再扫描一次。",
        named.join("、")
    )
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

/// Only a definite "no such file" counts; an unreadable path proves nothing.
pub(crate) fn is_gone(fs: &dyn MediaFs, path: &str) -> bool {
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
