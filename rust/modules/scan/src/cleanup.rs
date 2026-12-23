//! Deciding which rows are removed (Python: `scanner.cleanup_deleted_files`).
//!
//! Every doubt is settled by keeping rows: a stale one does little harm, while a new row
//! would start without the progress and favorites of the old one.

use std::io;

use mt_localmeta::{EntryKind, MediaFs};
use storage_api::args::RemovedFile;

use crate::known::{Distrust, Known};
use crate::offline::{is_not_found, judge, judge_empty, Verdict};
use crate::pairing::Files;
use crate::walk::normalize;

/// The numbers a removal was based on, for the audit log.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct CleanupReport {
    pub rows: usize,
    pub missing: usize,
    pub scanned: usize,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct CleanupPlan {
    pub movies: Vec<RemovedFile>,
    pub report: CleanupReport,
    /// Why other rows without a file stay.
    pub notice: Option<String>,
}

/// Why nothing can be said about the library, which also means that nothing is removed.
fn why_unavailable(fs: &dyn MediaFs, known: &Known) -> Option<String> {
    if known.rows.is_empty() {
        return None;
    }
    let reason = probe_media_root(fs, &known.root)?;
    tracing::warn!(
        "Scan cleanup skipped for {}: {reason}. {} existing records were \
         preserved — verify the mount, then rescan.",
        known.root,
        known.rows.len()
    );
    Some(reason)
}

/// Finishes a scan: writes down what the walk has seen and says which rows can go. Also
/// returns whether files were renamed or deleted since the scan started.
pub(crate) fn conclude(
    fs: &dyn MediaFs,
    known: &mut Known,
    walked: &Files,
    written: &[(i64, String)],
) -> (CleanupPlan, bool) {
    let vanished = known.vanished(fs, walked);
    let is_outdated = !vanished.is_empty() || !known.unsettled.is_empty();
    let mut verdict = Verdict::default();
    let mut notice = why_unavailable(fs, known);
    if notice.is_none() {
        verdict = if written.is_empty() {
            judge_empty(fs, known)
        } else {
            judge(fs, known, known.missing.iter().chain(&vanished))
        };
        // Again, because the disk may have gone offline while the rows were checked.
        notice = why_unavailable(fs, known);
    }
    if notice.is_some() {
        known.note_walk(fs, walked, written, None);
        let plan = CleanupPlan {
            notice,
            ..CleanupPlan::default()
        };
        return (plan, is_outdated);
    }
    verdict.deleted.retain(|row| !vanished.contains(row));
    known.note_walk(fs, walked, written, Some(&verdict));
    let plan = plan_cleanup(known, &verdict, written.len());
    (plan, is_outdated)
}

fn plan_cleanup(known: &Known, verdict: &Verdict, scanned: usize) -> CleanupPlan {
    let mut deleted = verdict.deleted.as_slice();
    let mut notices: Vec<_> = verdict.notice.iter().cloned().collect();
    if let Some(distrust) = known.distrust.filter(|_| !deleted.is_empty()) {
        notices.push(distrust.explain(deleted.len()));
        deleted = &[];
    }
    let notice = (!notices.is_empty()).then(|| notices.join(" "));
    if let Some(notice) = &notice {
        tracing::warn!("Scan cleanup for {}: {notice}", known.root);
    }
    CleanupPlan {
        movies: deleted
            .iter()
            .map(|row| known.to_remove(row, None))
            .collect(),
        report: CleanupReport {
            rows: known.rows.len(),
            missing: deleted.len(),
            scanned,
        },
        notice,
    }
}

impl Distrust {
    fn explain(self, rows: usize) -> String {
        match self {
            Self::Damaged => format!(
                "上次扫描的文件记录损坏了，无法确认 {rows} 部找不到文件的影片是不是真的删除了，\
                 这次先保留。请再扫描一次。"
            ),
            Self::NotSaved => format!(
                "扫描的文件记录保存失败，{rows} 部找不到文件的影片这次先保留。\
                 请检查数据目录的剩余空间和写入权限，然后重新扫描。"
            ),
            Self::Clock => format!(
                "这台机器的日期不对，{rows} 部找不到文件的影片这次先保留。\
                 请把日期和时间调对，然后重新扫描。"
            ),
        }
    }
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
