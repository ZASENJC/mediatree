//! A library before the walk, and what the scan writes down about it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use mt_localmeta::MediaFs;
use mt_store::queries::scan::KnownFile;
use mt_store::removed::{self, RemovedMovie};
use storage_api::args::{Fingerprint, MovieMove, RemovedFile};

use crate::cleanup::probe_media_root;
use crate::offline::{is_missing, judge, Verdict};
use crate::pairing::{content, find_changes, Changes, Files};
use crate::record::{fingerprint, Record, Seen, Snapshot};
use crate::volumes::{volume_of, Mounts};
use crate::walk::{list_videos, normalize, Library};

#[derive(Clone)]
pub(crate) struct Known {
    pub root: String,
    /// Device and inode of the media root.
    pub root_id: Option<(u64, u64)>,
    /// The paths by id, with the changes before the walk applied.
    pub rows: BTreeMap<i64, String>,
    /// Rows whose file is missing.
    pub missing: Vec<KnownFile>,
    /// Rows that could not be moved to where their file is.
    pub stuck: HashSet<i64>,
    /// What the last scan has recorded.
    pub recorded: Snapshot,
    /// Why this scan must not remove anything.
    pub distrust: Option<Distrust>,
    record: Record,
    /// The files there were when the scan started.
    files: Files,
    removed: Vec<RemovedMovie>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Distrust {
    Damaged,
    NotSaved,
}

impl Known {
    /// Also returns what has to be done to the rows before the walk.
    pub(crate) fn new(
        fs: &dyn MediaFs,
        library: &Library,
        rows: Vec<KnownFile>,
        data_dir: &Path,
    ) -> (Self, Changes) {
        let record = Record::new(data_dir, &library.media_root);
        let loaded = record.load();
        let root = normalize(&library.media_root);
        let mut known = Self {
            root_id: fs.stat(&root).ok().map(|stat| stat.id),
            files: files(fs, &root),
            root,
            rows: rows.iter().map(|row| (row.id, row.path.clone())).collect(),
            missing: Vec::new(),
            stuck: HashSet::new(),
            recorded: loaded.snapshot,
            distrust: loaded.is_damaged.then_some(Distrust::Damaged),
            record,
            removed: removed::list(data_dir, &library.media_root),
        };
        let mut changes = Changes::default();
        // Without any file the whole library is offline.
        if !known.files.is_empty() {
            let (recorded, files) = (&known.recorded, &known.files);
            (known.missing, changes) =
                find_changes(fs, library, &rows, recorded, files, &known.removed);
        }
        (known, changes)
    }

    /// What storaged keeps about rows it removes.
    pub(crate) fn to_remove(&self, rows: &[KnownFile]) -> Vec<RemovedFile> {
        let rows = rows.iter();
        rows.map(|row| RemovedFile {
            id: row.id,
            path: row.path.clone(),
            file: self.recorded.movies.get(&row.id).map(|seen| seen.file),
        })
        .collect()
    }

    /// Leaves out rows that were removed.
    pub(crate) fn forget(&mut self, rows: &[KnownFile]) {
        for row in rows {
            self.rows.remove(&row.id);
        }
    }

    /// Notes which rows have moved; `stuck` holds the ids of those that did not.
    pub(crate) fn note_moves(
        &mut self,
        fs: &dyn MediaFs,
        moves: &[MovieMove],
        stuck: HashSet<i64>,
    ) {
        let mut movers = HashMap::new();
        for change in moves {
            if stuck.contains(&change.id) {
                if is_missing(fs, &change.from) {
                    self.missing.push(KnownFile {
                        id: change.id,
                        path: change.from.clone(),
                    });
                }
                continue;
            }
            movers.insert(change.to.as_str(), change.id);
            if let Some(seen) = self.recorded.movies.get_mut(&change.id) {
                seen.path.clone_from(&change.to);
            }
            self.rows.insert(change.id, change.to.clone());
        }
        // storaged has replaced the rows that were there.
        self.rows
            .retain(|id, path| movers.get(path.as_str()).is_none_or(|mover| mover == id));
        self.stuck = stuck;
    }

    /// Notes which rows are missing, and since when. This has to be on disk before the scan
    /// adds rows, because later scans could not tell those from the old ones.
    pub(crate) fn note_missing(&mut self, fs: &dyn MediaFs, has_moved: bool) {
        if self.files.is_empty() {
            return;
        }
        let verdict = judge(fs, self, self.missing.iter(), now());
        let (missing_since, losses) = (verdict.missing_since, verdict.losses);
        let recorded = &mut self.recorded;
        if has_moved || recorded.missing_since != missing_since || recorded.losses != losses {
            recorded.missing_since = missing_since;
            recorded.losses = losses;
            self.save(None);
        }
    }

    /// Whether a file got its name while the scan was running. Its row can only be found by
    /// the next scan if the file does not get a new one now.
    pub(crate) fn is_for_next_scan(
        &self,
        fs: &dyn MediaFs,
        path: &str,
        file: &Fingerprint,
    ) -> bool {
        if self.files.contains_key(path) || self.rows.values().any(|known| known == path) {
            return false;
        }
        let is_same = |other: &Fingerprint| content(other) == content(file);
        let renamed = self.files.iter().filter(|(_, known)| is_same(known));
        let mut removed = self.removed.iter();
        renamed.into_iter().any(|(path, _)| is_missing(fs, path))
            || removed.any(|movie| movie.path == path || movie.file.as_ref().is_some_and(is_same))
    }

    /// The rows whose file has disappeared since the scan started, to another name or for
    /// good. The next scan finds out.
    pub(crate) fn vanished(&self, fs: &dyn MediaFs, walked: &Files) -> Vec<KnownFile> {
        if self.files.is_empty() {
            return Vec::new();
        }
        let missing: HashSet<_> = self.missing.iter().map(|row| row.id).collect();
        let unseen = self
            .rows
            .iter()
            .filter(|(id, path)| !walked.contains_key(*path) && !missing.contains(id));
        let vanished = unseen.filter(|(_, path)| is_missing(fs, path));
        vanished
            .map(|(id, path)| KnownFile {
                id: *id,
                path: path.clone(),
            })
            .collect()
    }

    /// Records what the walk has seen. Whatever is known about rows without a file stays, so
    /// that a disk that is offline is still recognised as such by later scans. `written` has
    /// the rows of the walk; without a `verdict` the library was offline.
    pub(crate) fn note_walk(
        &mut self,
        fs: &dyn MediaFs,
        walked: &Files,
        written: &[(i64, String)],
        verdict: Option<&Verdict>,
    ) {
        let recorded = &self.recorded;
        let mounts = Mounts::read(fs, &self.root);
        let mut next = Snapshot {
            mounts: mounts.of(&self.root, walked.keys()),
            missing_since: verdict.map_or_else(
                || recorded.missing_since.clone(),
                |verdict| verdict.missing_since.clone(),
            ),
            losses: verdict
                .map_or_else(|| recorded.losses.clone(), |verdict| verdict.losses.clone()),
            ..Snapshot::default()
        };
        let mut file_systems = HashMap::new();
        for (id, path) in written {
            let Some(file) = walked.get(path).filter(|_| !self.stuck.contains(id)) else {
                continue;
            };
            let volume = volume_of(&self.root, path, |folder| next.mounts.contains(folder));
            let file_system = file_systems.entry(volume.to_owned());
            let seen = Seen {
                path: path.clone(),
                file: *file,
                file_system: *file_system.or_insert_with(|| fs.file_system(volume)),
            };
            next.movies.insert(*id, seen);
        }
        for (id, path) in &self.rows {
            if next.movies.contains_key(id) {
                continue;
            }
            if let Some(seen) = recorded.movies.get(id) {
                next.movies.insert(*id, seen.clone());
            }
            let mount = volume_of(&self.root, path, |folder| recorded.mounts.contains(folder));
            next.mounts.extend(recorded.mounts.get(mount).cloned());
        }
        self.save(Some(next));
    }

    /// Replaces the record by `next`, or writes down the changes that were made to it.
    fn save(&mut self, next: Option<Snapshot>) {
        if self.distrust.is_none() && next.as_ref() == Some(&self.recorded) {
            return;
        }
        if let Some(next) = next {
            self.recorded = next;
        }
        if let Err(error) = self.record.save(&self.recorded) {
            tracing::warn!("没能保存扫描的文件记录: {}: {error}", self.root);
            self.distrust = Some(Distrust::NotSaved);
        }
    }
}

/// Empty as well when the media root is not available.
fn files(fs: &dyn MediaFs, root: &str) -> Files {
    if probe_media_root(fs, root).is_some() {
        return Files::new();
    }
    let paths = list_videos(fs, root).into_iter();
    paths
        .filter_map(|path| {
            let file = fingerprint(&fs.stat(&path).ok()?);
            Some((path, file))
        })
        .collect()
}

pub(crate) fn now() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| i64::try_from(now.as_secs()).unwrap_or(i64::MAX))
}
