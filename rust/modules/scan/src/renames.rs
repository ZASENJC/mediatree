//! What a scan knows before it walks, and which files were renamed since the last one.
//!
//! The progress, favorites, tags and categories of a movie all hang on the id of its row, so
//! a renamed file keeps its row (DIFF-111).

use std::collections::{HashMap, HashSet};
use std::path::Path;

use mt_localmeta::MediaFs;
use mt_store::queries::scan::KnownFile;
use storage_api::args::MovieMove;

use crate::cleanup::{mass_loss, probe_media_root};
use crate::identity::Identity;
use crate::offline::{broken_link, is_missing, sort_out};
use crate::record::{volume_of, Fingerprint, Record, Snapshot};
use crate::walk::{list_videos, normalize, Library};

/// A library before the walk, with `renames` already applied.
pub(crate) struct Known {
    pub root: String,
    /// Device and inode of the media root.
    pub root_id: Option<(u64, u64)>,
    pub renames: Vec<MovieMove>,
    /// Rows whose file is missing. One that disappears later may have been renamed, so its
    /// row is left to the next scan.
    pub missing: Vec<KnownFile>,
    /// Rows whose file is missing behind a link that is still there, with that link.
    pub unlinked: Vec<(KnownFile, String)>,
    /// What the last scan has recorded.
    pub recorded: Snapshot,
    ids: HashMap<String, i64>,
    record: Record,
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
        let root = normalize(&library.media_root);
        let is_available = probe_media_root(fs, &root).is_none();
        let mut known = Self {
            root_id: fs.stat(&root).ok().map(|stat| stat.id),
            root,
            renames: Vec::new(),
            missing: Vec::new(),
            unlinked: Vec::new(),
            recorded: record.load(),
            ids: rows.iter().map(|row| (row.path.clone(), row.id)).collect(),
            record,
            present: HashMap::new(),
        };
        for row in rows {
            if !is_available || !is_missing(fs, &row.path) {
                if let Some(file) = known.recorded.files.get(&row.path) {
                    let paths = known.present.entry(file.content()).or_default();
                    paths.push(row.path);
                }
            } else if let Some(link) = broken_link(fs, &known.root, &row.path) {
                known.unlinked.push((row.clone(), link.to_owned()));
            } else {
                known.missing.push(row);
            }
        }
        known.renames = known.find_renames(fs, library);
        for change in &known.renames {
            if let Some(id) = known.ids.remove(&change.from) {
                known.ids.insert(change.to.clone(), id);
            }
        }
        let ids = &known.ids;
        known.missing.retain(|row| ids.contains_key(&row.path));
        if is_available {
            known.note_loss(fs);
        }
        known
    }

    pub(crate) fn len(&self) -> usize {
        self.ids.len()
    }

    /// The paths of the rows with an id up to `last_id`.
    pub(crate) fn rows_up_to(&self, last_id: i64) -> impl Iterator<Item = &str> {
        let rows = self.ids.iter().filter(move |(_, id)| **id <= last_id);
        rows.map(|(path, _)| path.as_str())
    }

    /// Notes whether a large part of the library is missing. This has to be on disk before
    /// the scan adds rows, because later scans could not tell those from the old ones.
    fn note_loss(&mut self, fs: &dyn MediaFs) {
        let verdict = sort_out(fs, self);
        let is_loss = mass_loss(self, &verdict).is_some();
        let before = self.recorded.last_id_before_loss;
        let last_id = before.or_else(|| self.ids.values().max().copied());
        let last_id = last_id.filter(|_| is_loss);
        if last_id != before {
            self.recorded.last_id_before_loss = last_id;
            self.record.save(&self.recorded);
        }
    }

    /// Whether a file got its name while the scan was running. Its row can only be found by
    /// the next scan if the file does not get a new one now.
    pub(crate) fn was_just_renamed(&self, fs: &dyn MediaFs, path: &str, file: Fingerprint) -> bool {
        let same_content = self.present.get(&file.content());
        !self.ids.contains_key(path)
            && same_content.is_some_and(|paths| paths.iter().any(|path| is_missing(fs, path)))
    }

    /// Whether files have disappeared since the scan started, to another name or for good.
    pub(crate) fn has_lost_files(&self, fs: &dyn MediaFs, walked: &Snapshot) -> bool {
        let unlinked = self.unlinked.iter().map(|(row, _)| row);
        let missing: HashSet<_> = self
            .missing
            .iter()
            .chain(unlinked)
            .map(|row| row.id)
            .collect();
        let mut unseen = self
            .ids
            .iter()
            .filter(|(path, id)| !walked.files.contains_key(*path) && !missing.contains(id));
        let is_available = self.root_id.is_some();
        is_available && unseen.any(|(path, _)| is_missing(fs, path))
    }

    /// Records what the walk has seen. Whatever is known about rows without a file stays, so
    /// that a disk that is offline is still recognised as such by later scans.
    pub(crate) fn save(&self, walked: Snapshot, removed: &[i64]) {
        let removed: HashSet<_> = removed.iter().collect();
        let mut next = Snapshot {
            last_id_before_loss: self.recorded.last_id_before_loss,
            ..walked
        };
        let moves = self.renames.iter().map(|change| (&change.to, &change.from));
        let old_paths: HashMap<_, _> = moves.collect();
        let unseen: Vec<_> = self
            .ids
            .iter()
            .filter(|(path, id)| !next.files.contains_key(*path) && !removed.contains(id))
            .map(|(path, _)| path)
            .collect();
        for path in unseen {
            let recorded = &self.recorded;
            let old_path = *old_paths.get(path).unwrap_or(&path);
            if let Some(file) = recorded.files.get(old_path) {
                next.files.insert(path.clone(), *file);
            }
            let mount = volume_of(&recorded.mounts, &self.root, path);
            next.mounts.extend(recorded.mounts.get(mount).cloned());
        }
        if next != self.recorded {
            self.record.save(&next);
        }
    }

    /// Pairs rows without a file with files without a row. Size and modification time have
    /// to match, and only one row and one file may have them.
    fn find_renames(&self, fs: &dyn MediaFs, library: &Library) -> Vec<MovieMove> {
        let mut candidates: HashMap<_, (Vec<&str>, Vec<String>)> = HashMap::new();
        for row in &self.missing {
            if let Some(file) = self.recorded.files.get(&row.path) {
                let (rows, _) = candidates.entry(file.content()).or_default();
                rows.push(&row.path);
            }
        }
        if candidates.is_empty() {
            return Vec::new();
        }
        let paths = list_videos(fs, &self.root).into_iter();
        for path in paths.filter(|path| !self.ids.contains_key(path)) {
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
                id: *self.ids.get(*from)?,
                from: (*from).to_owned(),
                to: to.clone(),
                forget_scraped: Identity::of(library, from) != Identity::of(library, to),
            })
        });
        pairs.collect()
    }
}
