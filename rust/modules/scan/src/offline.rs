//! Telling a disk that is offline from deleted files (DIFF-110).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io;

use mt_localmeta::{split_path, MediaFs};
use mt_store::queries::scan::KnownFile;

use crate::known::Known;
use crate::losses::{find_losses, Row};
use crate::record::{Loss, CLOCK_SET};
use crate::volumes::{volume_of, Mounts};

/// How long rows are kept in case a disk comes back, in seconds.
pub(crate) const PATIENCE: i64 = 30 * 24 * 3600;

/// The rows without a file.
#[derive(Debug, Default)]
pub(crate) struct Verdict {
    /// Nothing speaks against removing these.
    pub deleted: Vec<KnownFile>,
    /// Since when the others have been missing, and those that have been for too long. Rows
    /// behind a broken link are not listed, because the link says that they are still wanted.
    pub missing_since: BTreeMap<String, i64>,
    pub losses: BTreeSet<Loss>,
    /// Tells the user about the rows that stay.
    pub notice: Option<String>,
}

/// Why a row stays although its file is missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Cause {
    /// A folder the last scan saw as a mount is none any more, or is empty.
    Unmounted,
    /// The file was on another file system.
    Replaced,
    /// An empty folder, and the last scan has not seen the file.
    Empty,
    /// Most files of the folder have disappeared at once.
    Loss,
    /// The link is there, but not what it points to.
    Link,
    /// The file has another name now, but the row could not follow.
    Stuck,
    /// It had to wait when the last scan was done, and only the reason is gone.
    Waiting,
}

/// Judges those of the `missing` rows whose file is not back.
///
/// The files are looked at first and their disks afterwards. So a disk that goes offline in
/// between counts as offline.
pub(crate) fn judge<'a>(
    fs: &dyn MediaFs,
    known: &'a Known,
    missing: impl Iterator<Item = &'a KnownFile>,
) -> Verdict {
    let missing: Vec<_> = missing.filter(|row| is_missing(fs, &row.path)).collect();
    let mut verdict = Verdict {
        missing_since: known.held_since(),
        ..Verdict::default()
    };
    if missing.is_empty() {
        return verdict;
    }
    let mut disks = Disks {
        fs,
        known,
        mounts: Mounts::read(fs, &known.root),
        online: HashMap::new(),
        empty: HashMap::new(),
    };
    let causes = missing.iter().map(|row| disks.cause(row));
    let causes: Vec<Option<(&str, Cause)>> = causes.collect();
    let losses = losses(known, &missing, &causes);

    let mut kept: BTreeMap<(&str, Cause), usize> = BTreeMap::new();
    for (row, cause) in missing.iter().zip(causes) {
        let in_loss = || {
            let loss = losses.iter().find(|loss| loss.contains(row.id, &row.path));
            loss.map(|loss| (loss.folder.as_str(), Cause::Loss))
        };
        // When half of a disk is back, the rest has no other reason to wait.
        let is_waiting = known.recorded.missing_since.contains_key(&row.path);
        let waiting = is_waiting.then_some((known.root.as_str(), Cause::Waiting));
        let Some((folder, cause)) = cause.or_else(in_loss).or(waiting) else {
            verdict.deleted.push((*row).clone());
            continue;
        };
        if cause == Cause::Link || verdict.keep(known, row) {
            *kept.entry((folder, cause)).or_default() += 1;
        }
    }
    verdict.notice = notice(&kept);
    verdict.losses = losses;
    verdict
}

/// Judges a library that can be read and has no files at all. As long as the file system is
/// another one than before, that is a disk that is offline, however long it takes.
pub(crate) fn judge_empty(fs: &dyn MediaFs, known: &Known) -> Verdict {
    let (root, recorded) = (known.root.as_str(), &known.recorded);
    let mut verdict = Verdict {
        losses: recorded.losses.clone(),
        ..Verdict::default()
    };
    // Its disk is looked at after the file, as in `judge`.
    let is_gone = |path: &str| is_missing(fs, path) && first_existing(fs, root, path).is_ok();
    let gone: HashSet<_> = known.rows.values().filter(|path| is_gone(path)).collect();
    let mounts = Mounts::read(fs, root);
    let mut has_kept = false;
    for (id, path) in &known.rows {
        let volume = volume_of(root, path, |folder| mounts.contains(folder));
        let seen = recorded.seen(*id, path).filter(|_| gone.contains(path));
        if seen.is_some_and(|seen| seen.file_system == fs.file_system(volume)) {
            let (id, path) = (*id, path.clone());
            has_kept |= verdict.keep(known, &KnownFile { id, path });
        } else {
            let since = recorded.missing_since.get_key_value(path);
            let since = since.map(|(path, since)| (path.clone(), *since));
            verdict.missing_since.extend(since);
            has_kept = true;
        }
    }
    let notice = "media root is reachable but no media files were found while the database \
                  still has records";
    verdict.notice = has_kept.then(|| notice.to_owned());
    verdict
}

impl Verdict {
    /// Notes since when a row has been missing. Returns whether it stays; it has to go when
    /// that is too long ago.
    fn keep(&mut self, known: &Known, row: &KnownFile) -> bool {
        let (now, has_clock) = (known.now, known.now >= CLOCK_SET);
        let since = known.recorded.missing_since.get(&row.path).copied();
        // The clock may have been wrong when the date was noted.
        let since = since.filter(|since| !has_clock || (CLOCK_SET..=now).contains(since));
        let since = since.unwrap_or(now);
        self.missing_since.insert(row.path.clone(), since);
        let is_over = has_clock && now - since >= PATIENCE;
        if is_over {
            self.deleted.push(row.clone());
        }
        !is_over
    }
}

/// The folders that have lost most of their files, disregarding rows with a `cause`.
fn losses(
    known: &Known,
    missing: &[&KnownFile],
    causes: &[Option<(&str, Cause)>],
) -> BTreeSet<Loss> {
    let missing = missing.iter().zip(causes);
    let is_explained: HashMap<i64, bool> = missing
        .map(|(row, cause)| (row.id, cause.is_some()))
        .collect();
    let rows = known.rows.iter().map(|(id, path)| Row {
        id: *id,
        path,
        is_missing: is_explained.contains_key(id),
    });
    let rows: Vec<_> = rows
        .filter(|row| is_explained.get(&row.id) != Some(&true))
        .collect();
    let (root, recorded) = (&known.root, &known.recorded.losses);
    find_losses(root, known.rows.len(), &rows, recorded)
}

/// Whether the system says for certain that there is no such file. An unreadable path proves
/// nothing.
pub(crate) fn is_missing(fs: &dyn MediaFs, path: &str) -> bool {
    fs.stat(path).is_err_and(|error| is_not_found(&error))
}

pub(crate) fn is_not_found(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

/// What is known about the disks of a library while its rows are judged.
struct Disks<'a> {
    fs: &'a dyn MediaFs,
    known: &'a Known,
    mounts: Mounts<'a>,
    /// Whether a recorded mount is still there and has something on it.
    online: HashMap<&'a str, bool>,
    /// Whether a folder is empty.
    empty: HashMap<&'a str, bool>,
}

impl<'a> Disks<'a> {
    /// Why this row cannot be judged, and the folder where that shows.
    fn cause<'r: 'a>(&mut self, row: &'r KnownFile) -> Option<(&'a str, Cause)> {
        let (fs, known) = (self.fs, self.known);
        let (root, path) = (known.root.as_str(), row.path.as_str());
        if known.stuck.contains(&row.id) {
            return Some((split_path(path).0, Cause::Stuck));
        }
        let level = match first_existing(fs, root, path) {
            Ok(level) => level,
            Err(link) => return Some((split_path(link).0, Cause::Link)),
        };
        let recorded = &known.recorded.mounts;
        let before = volume_of(root, path, |folder| recorded.contains(folder));
        if recorded.contains(before) {
            let is_online = *self.online.entry(before).or_insert_with(|| {
                self.mounts.contains(before) && !is_empty(fs, before).unwrap_or(true)
            });
            if !is_online {
                return Some((before, Cause::Unmounted));
            }
        }
        let Some(seen) = known.recorded.seen(row.id, path) else {
            // Only the record could tell that this is no mount.
            let state = self.empty.entry(level);
            let state = state.or_insert_with(|| is_empty(fs, level).unwrap_or(false));
            return state.then_some((level, Cause::Empty));
        };
        let volume = volume_of(root, path, |folder| self.mounts.contains(folder));
        (seen.file_system != fs.file_system(volume)).then_some((volume, Cause::Replaced))
    }
}

/// The first folder above a missing file that exists, or the link on the way that leads
/// nowhere.
fn first_existing<'p>(fs: &dyn MediaFs, root: &str, path: &'p str) -> Result<&'p str, &'p str> {
    let mut level = path;
    while level.len() > root.len() && is_missing(fs, level) {
        if fs.is_link(level) {
            return Err(level);
        }
        level = split_path(level).0;
    }
    Ok(level)
}

fn is_empty(fs: &dyn MediaFs, folder: &str) -> Option<bool> {
    fs.read_dir(folder).ok().map(|entries| entries.is_empty())
}

const FOLDERS_NAMED: usize = 3;

fn notice(kept: &BTreeMap<(&str, Cause), usize>) -> Option<String> {
    let named = kept.iter().take(FOLDERS_NAMED);
    let mut text: String = named
        .map(|((folder, cause), rows)| cause.explain(folder, *rows))
        .collect();
    let others = kept.values().skip(FOLDERS_NAMED);
    if others.len() > 0 {
        let (count, rows) = (others.len(), others.sum::<usize>());
        text += &format!("另有 {count} 个文件夹也有这种情况，共 {rows} 部影片。");
    }
    (!text.is_empty()).then_some(text)
}

impl Cause {
    fn explain(self, folder: &str, rows: usize) -> String {
        let (what, remedy) = match self {
            Self::Unmounted => ("没有连上磁盘，或磁盘是空的", "连上磁盘"),
            Self::Replaced => ("所在的磁盘和上次扫描时不同", "换回原来的磁盘"),
            Self::Empty => ("是空的，可能是磁盘没有连上", "连上磁盘"),
            Self::Loss => ("一下子少了一半以上的影片，可能是磁盘没有连上", "连上磁盘"),
            Self::Link => {
                return format!(
                    "“{folder}”里的链接打不开，{rows} 部影片找不到文件，记录先保留。\
                     把链接指向的磁盘连上后重新扫描即可；如果确实不要了，请删除这些链接，再扫描一次。"
                )
            }
            Self::Stuck => {
                return format!(
                    "“{folder}”里 {rows} 部影片的文件改了名，记录没能跟着移过去，先原样保留，\
                     下次扫描会再试；连续 30 天都不行才会删除。"
                )
            }
            Self::Waiting => {
                return format!(
                    "“{folder}”里之前一起找不到的影片还有 {rows} 部没有回来，记录先保留；\
                     连续 30 天都找不到就会删除。如果确实不要了，可以现在就在网页上删除。"
                )
            }
        };
        format!(
            "“{folder}”{what}，{rows} 部影片找不到文件，记录先保留。{remedy}后重新扫描即可；\
             连续 30 天都找不到就会删除。如果确实不要了，可以现在就在网页上删除。"
        )
    }
}
