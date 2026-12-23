//! Many files that disappear at once are more likely on a disk that is offline than deleted
//! (Python: the 50 % guard of `scanner.cleanup_deleted_files`).

use std::collections::{BTreeMap, BTreeSet};

use crate::record::Loss;
use crate::volumes::is_inside;

pub(crate) const RATIO_GUARD_MIN_ROWS: usize = 20;
pub(crate) const MAX_REMOVAL_PERCENT: usize = 50;

/// A row whose disk does not explain what has happened to its file.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Row<'a> {
    pub id: i64,
    pub path: &'a str,
    pub is_missing: bool,
}

fn is_mostly_missing(missing: usize, all: usize) -> bool {
    missing * 100 > all * MAX_REMOVAL_PERCENT
}

fn count_missing(rows: &[Row<'_>]) -> usize {
    rows.iter().filter(|row| row.is_missing).count()
}

/// The folders that have lost most of their files: those `known` from earlier scans as long
/// as that is still true, and new ones. `total` is the size of the whole library.
pub(crate) fn find_losses(
    root: &str,
    total: usize,
    rows: &[Row<'_>],
    known: &BTreeSet<Loss>,
) -> BTreeSet<Loss> {
    let mut losses = BTreeSet::new();
    let mut rest = rows.to_vec();
    for loss in known {
        let (inside, outside): (Vec<_>, _) =
            rest.iter().partition(|row| loss.contains(row.id, row.path));
        if is_mostly_missing(count_missing(&inside), inside.len()) {
            losses.insert(loss.clone());
            rest = outside;
        }
    }
    let is_loss = is_mostly_missing(count_missing(&rest), rest.len());
    if total >= RATIO_GUARD_MIN_ROWS && is_loss {
        let last_id = rest.iter().map(|row| row.id).max().unwrap_or_default();
        let folders = affected(root, &rest).into_iter();
        losses.extend(folders.map(|folder| Loss { folder, last_id }));
    }
    losses
}

impl Loss {
    pub(crate) fn contains(&self, id: i64, path: &str) -> bool {
        id <= self.last_id && is_inside(&self.folder, path)
    }
}

/// Narrows a loss down to the folders below `folder` that hold nine tenths of what is
/// missing, so that the other folders are cleaned up as usual.
fn affected(folder: &str, rows: &[Row<'_>]) -> Vec<String> {
    let missing = count_missing(rows);
    if missing == rows.len() {
        return vec![folder.to_owned()];
    }
    let mut children: BTreeMap<&str, Vec<Row<'_>>> = BTreeMap::new();
    for row in rows {
        if let Some(child) = child_of(folder, row.path) {
            children.entry(child).or_default().push(*row);
        }
    }
    children.retain(|_, rows| is_mostly_missing(count_missing(rows), rows.len()));
    let in_children: usize = children.values().map(|rows| count_missing(rows)).sum();
    if in_children * 10 < missing * 9 {
        return vec![folder.to_owned()];
    }
    let children = children.into_iter();
    children
        .flat_map(|(child, rows)| affected(child, &rows))
        .collect()
}

/// The folder directly below `folder` that `path` is in.
fn child_of<'a>(folder: &str, path: &'a str) -> Option<&'a str> {
    let start = folder.trim_end_matches('/').len() + 1;
    let end = path.get(start..)?.find('/')?;
    path.get(..start + end)
}
