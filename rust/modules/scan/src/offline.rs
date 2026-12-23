//! Telling a disk that is offline from deleted files (DIFF-110).

use std::collections::{BTreeMap, HashMap};
use std::io;

use mt_localmeta::{split_path, MediaFs};
use mt_store::queries::scan::KnownFile;

use crate::record::{folder_above, is_mount, volume_of};
use crate::renames::Known;

/// The rows without a file.
#[derive(Debug, Default)]
pub(crate) struct Verdict<'a> {
    /// Nothing speaks against removing these.
    pub deleted: Vec<&'a KnownFile>,
    /// The ids of the others.
    pub kept: Vec<i64>,
    /// Tells the user about the others.
    pub notice: Option<String>,
}

/// Why rows stay although their file is missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Cause {
    /// A folder the last scan saw as a mount is none any more, or is empty.
    Unmounted,
    /// Another file system is mounted there, and most files are missing.
    Replaced,
    /// An empty folder nothing is known about.
    Empty,
    /// The link is there, but not what it points to.
    Link,
}

/// Sorts the rows whose file was missing when the scan started, leaving out files that are
/// back.
///
/// The files are looked at first and their disks afterwards. So a disk that goes offline in
/// between counts as offline.
pub(crate) fn sort_out<'a>(fs: &dyn MediaFs, known: &'a Known) -> Verdict<'a> {
    let mut kept: BTreeMap<(&str, Cause), Vec<i64>> = BTreeMap::new();
    for (row, link) in &known.unlinked {
        if is_missing(fs, &row.path) {
            let folder = split_path(link).0;
            kept.entry((folder, Cause::Link)).or_default().push(row.id);
        }
    }
    let mut by_volume: BTreeMap<_, Vec<&KnownFile>> = BTreeMap::new();
    for row in known.missing.iter().filter(|row| is_missing(fs, &row.path)) {
        let file = known.recorded.files.get(&row.path);
        let volume = volume_of(&known.recorded.mounts, &known.root, &row.path);
        let file_system = file.map(|file| file.file_system);
        by_volume
            .entry((volume, file_system))
            .or_default()
            .push(row);
    }
    let mut deleted = Vec::new();
    let mut folders = HashMap::new();
    for ((volume, file_system), rows) in by_volume {
        if let Some(cause) = lost(fs, known, volume, file_system, rows.len()) {
            let ids = rows.iter().map(|row| row.id);
            kept.entry((volume, cause)).or_default().extend(ids);
            continue;
        }
        for row in rows {
            // Only the record can tell that an empty folder is no mount.
            let parent = split_path(&row.path).0;
            let empty = folders
                .entry(parent)
                .or_insert_with(|| empty_folder(fs, &known.root, &row.path));
            match *empty {
                Some(folder) if file_system.is_none() => {
                    kept.entry((folder, Cause::Empty)).or_default().push(row.id);
                }
                _ => deleted.push(row),
            }
        }
    }
    Verdict {
        deleted,
        notice: notice(&kept),
        kept: kept.into_values().flatten().collect(),
    }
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

/// The level of a missing path, below `root`, that is a link without a target.
pub(crate) fn broken_link<'a>(fs: &dyn MediaFs, root: &str, path: &'a str) -> Option<&'a str> {
    let mut path = path;
    while path.len() > root.len() && fs.stat(path).is_err() {
        if fs.is_link(path) {
            return Some(path);
        }
        path = split_path(path).0;
    }
    None
}

/// Why the `missing` rows of a volume cannot be judged. `recorded` is the file system the
/// last scan has found them on; the outer `None` stands for rows it did not know.
fn lost(
    fs: &dyn MediaFs,
    known: &Known,
    volume: &str,
    recorded: Option<Option<u64>>,
    missing: usize,
) -> Option<Cause> {
    let record = &known.recorded;
    let is_mounted = || is_mount(fs, volume) == Some(true) && !is_empty(fs, volume);
    if record.mounts.contains(volume) && !is_mounted() {
        return Some(Cause::Unmounted);
    }
    let recorded = recorded.flatten()?;
    if fs.file_system(volume)? == recorded {
        return None;
    }
    let same = record.files.iter().filter(|(path, file)| {
        file.file_system == Some(recorded) && volume_of(&record.mounts, &known.root, path) == volume
    });
    // After a move to a new disk most files are still there.
    (missing * 2 >= same.count()).then_some(Cause::Replaced)
}

/// The closest folder above that still exists, when it is empty and not the media root.
fn empty_folder<'a>(fs: &dyn MediaFs, root: &str, path: &'a str) -> Option<&'a str> {
    let folder = folder_above(path, |folder| !is_missing(fs, folder))?;
    (folder.len() > root.len() && is_empty(fs, folder)).then_some(folder)
}

fn is_empty(fs: &dyn MediaFs, folder: &str) -> bool {
    fs.read_dir(folder).is_ok_and(|entries| entries.is_empty())
}

const FOLDERS_NAMED: usize = 3;

fn notice(kept: &BTreeMap<(&str, Cause), Vec<i64>>) -> Option<String> {
    let named = kept.iter().take(FOLDERS_NAMED);
    let mut text: String = named
        .map(|((folder, cause), ids)| cause.explain(folder, ids.len()))
        .collect();
    let others = kept.values().skip(FOLDERS_NAMED);
    if others.len() > 0 {
        let count = others.len();
        let rows: usize = others.map(Vec::len).sum();
        text += &format!("另有 {count} 个文件夹情况相同，共 {rows} 部影片。");
    }
    (!text.is_empty()).then_some(text)
}

impl Cause {
    fn explain(self, folder: &str, rows: usize) -> String {
        let (what, remedy, or_else) = match self {
            Self::Unmounted => ("没有连上磁盘，或磁盘是空的", "连上", "在网页上删除这些影片"),
            Self::Replaced => ("换成了另一块磁盘", "换回来", "在网页上删除这些影片"),
            Self::Empty => (
                "是空的，可能是磁盘没有连上",
                "连上",
                "删除这个空文件夹，再扫描一次",
            ),
            Self::Link => (
                "里的链接打不开",
                "把链接指向的磁盘连上",
                "删除这些链接，再扫描一次",
            ),
        };
        format!(
            "“{folder}”{what}，原有的 {rows} 部影片找不到文件，记录没有删除。{remedy}后重新扫描即可；\
             如果确实不要了，请{or_else}。"
        )
    }
}
