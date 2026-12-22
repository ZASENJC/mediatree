//! Recognising renamed files, so that they keep their row (DIFF-111).
//!
//! The progress, favorites, tags and categories of a movie all hang on the id of its row.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use mt_localmeta::MediaFs;
use mt_store::queries::scan::KnownFile;
use storage_api::args::MovieMove;

use crate::cleanup::{is_gone, probe_media_root};
use crate::identity::Identity;
use crate::record::{Files, Fingerprint, Record};
use crate::walk::{list_videos, Library};

/// What is known about a library before the walk, with `renames` already applied.
pub(crate) struct Known {
    pub renames: Vec<MovieMove>,
    /// Rows whose file is gone. One that disappears later may have been renamed, so its row
    /// is left to the next scan.
    pub missing: Vec<KnownFile>,
    ids: HashMap<String, i64>,
    is_available: bool,
    record: Record,
    /// The record as the last scan left it.
    recorded: Files,
    /// The recorded paths of the files that are present, by content.
    present: HashMap<(u64, i64), Vec<String>>,
}

impl Known {
    pub(crate) fn new(
        fs: &dyn MediaFs,
        library: &Library,
        rows: Vec<KnownFile>,
        data_dir: &Path,
    ) -> Self {
        let record = Record::new(data_dir, &library.media_root);
        let recorded = record.load();
        let is_available = probe_media_root(fs, &library.media_root).is_none();
        let gone = rows
            .iter()
            .filter(|row| is_available && is_gone(fs, &row.path));
        let mut missing: Vec<_> = gone.cloned().collect();
        let mut ids: HashMap<_, _> = rows.into_iter().map(|row| (row.path, row.id)).collect();

        let absent: HashSet<_> = missing.iter().map(|row| row.path.as_str()).collect();
        let mut present: HashMap<_, Vec<_>> = HashMap::new();
        for (path, file) in &recorded {
            if ids.contains_key(path) && !absent.contains(path.as_str()) {
                let paths = present.entry(file.content()).or_default();
                paths.push(path.clone());
            }
        }
        let renames = find_renames(fs, library, &ids, &missing, &recorded);
        for change in &renames {
            if let Some(id) = ids.remove(&change.from) {
                ids.insert(change.to.clone(), id);
            }
        }
        missing.retain(|row| ids.contains_key(&row.path));
        Self {
            renames,
            missing,
            ids,
            is_available,
            record,
            recorded,
            present,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.ids.len()
    }

    /// Whether a file got its name while the scan was running. Its row can only be found by
    /// the next scan if the file does not get a new one now.
    pub(crate) fn was_just_renamed(&self, fs: &dyn MediaFs, path: &str, file: Fingerprint) -> bool {
        let same_content = self.present.get(&file.content());
        !self.ids.contains_key(path)
            && same_content.is_some_and(|paths| paths.iter().any(|path| is_gone(fs, path)))
    }

    /// Whether files have disappeared since the scan started, to another name or for good.
    pub(crate) fn has_lost_files(&self, fs: &dyn MediaFs, walked: &Files) -> bool {
        let missing: HashSet<_> = self.missing.iter().map(|row| row.id).collect();
        let mut unseen = self.ids.iter().filter(|(path, id)| {
            self.is_available && !walked.contains_key(*path) && !missing.contains(id)
        });
        unseen.any(|(path, _)| is_gone(fs, path))
    }

    /// Records the files the walk has found. Other rows keep their entry, so that a file on
    /// a disk that is offline now is still recognised later.
    pub(crate) fn save(&self, walked: Files, removed: &[i64]) {
        let removed: HashSet<_> = removed.iter().collect();
        let new_paths = self.renames.iter().map(|change| (&change.from, &change.to));
        let new_paths: HashMap<_, _> = new_paths.collect();
        let mut files: Files = self
            .recorded
            .iter()
            .map(|(path, file)| (*new_paths.get(path).unwrap_or(&path), *file))
            .filter(|(path, _)| self.ids.get(*path).is_some_and(|id| !removed.contains(id)))
            .map(|(path, file)| (path.clone(), file))
            .collect();
        files.extend(walked);
        if files != self.recorded {
            self.record.save(&files);
        }
    }
}

/// Pairs rows without a file with files without a row. Size and modification time have to
/// match, and only one row and one file may have them.
fn find_renames(
    fs: &dyn MediaFs,
    library: &Library,
    ids: &HashMap<String, i64>,
    missing: &[KnownFile],
    recorded: &Files,
) -> Vec<MovieMove> {
    let mut candidates: HashMap<_, (Vec<&str>, Vec<String>)> = HashMap::new();
    for row in missing {
        if let Some(file) = recorded.get(&row.path) {
            let (rows, _) = candidates.entry(file.content()).or_default();
            rows.push(&row.path);
        }
    }
    if candidates.is_empty() {
        return Vec::new();
    }
    let paths = list_videos(fs, &library.media_root).into_iter();
    for path in paths.filter(|path| !ids.contains_key(path)) {
        let Ok(stat) = fs.stat(&path) else { continue };
        if let Some((_, files)) = candidates.get_mut(&Fingerprint::of(&stat).content()) {
            files.push(path);
        }
    }
    let pairs = candidates.into_values().filter_map(|(rows, files)| {
        let ([from], [to]) = (rows.as_slice(), files.as_slice()) else {
            return None;
        };
        Some(MovieMove {
            from: (*from).to_owned(),
            to: to.clone(),
            forget_scraped: Identity::of(library, from) != Identity::of(library, to),
        })
    });
    pairs.collect()
}
