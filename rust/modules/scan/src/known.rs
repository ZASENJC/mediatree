//! A library before the walk, and what the scan writes down about it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::mem;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use mt_localmeta::{split_path, MediaFs};
use mt_store::queries::scan::KnownFile;
use mt_store::removed::{self, RemovedMovie, TakenBack};
use storage_api::args::{Fingerprint, MovieMove, RemovedFile};

use crate::listing::{has_fixed_number, list_videos, Videos};
use crate::offline::{is_missing, is_not_found, judge, Verdict};
use crate::pairing::{content, find_changes, instance, Changes, Content, Files};
use crate::record::{fingerprint, Record, Seen, Snapshot, CLOCK_SET};
use crate::volumes::{volume_of, Volumes};
use crate::walk::{normalize, Library};

/// What the database has about a library.
#[derive(Debug, Clone, Default)]
pub(crate) struct Stored {
    pub rows: Vec<KnownFile>,
    /// The movies with progress, tags or categories.
    pub in_use: HashSet<i64>,
    pub taken_back: TakenBack,
}

#[derive(Clone)]
pub(crate) struct Known {
    pub root: String,
    /// The paths by id, with the changes before the walk applied.
    pub rows: BTreeMap<i64, String>,
    /// Rows whose file is missing.
    pub missing: Vec<KnownFile>,
    /// Rows that could not be moved to where their file is.
    pub stuck: HashSet<i64>,
    /// Rows whose file may be in one of the `unsettled` folders. Nothing is done about them.
    held: HashSet<i64>,
    /// Folders whose files kept changing their names, so that another scan is needed.
    pub unsettled: HashSet<String>,
    /// The files that rows had which are missing now or have made way.
    lost: HashSet<Content>,
    /// What the last scan has recorded.
    pub recorded: Snapshot,
    /// Why this scan must not remove anything.
    pub distrust: Option<Distrust>,
    /// When the scan started, in seconds since 1970.
    pub now: i64,
    record: Record,
    /// The files there were when the scan started, without those in `unsettled` folders.
    files: Files,
    /// Where they were.
    volumes: Volumes,
    removed: Vec<RemovedMovie>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Distrust {
    Damaged,
    NotSaved,
    Clock,
}

impl Known {
    /// Also returns what has to be done to the rows before the walk.
    pub(crate) fn new(
        fs: &dyn MediaFs,
        library: &Library,
        stored: &Stored,
        data_dir: &Path,
        now: i64,
    ) -> (Self, Changes) {
        let record = Record::new(data_dir, &library.media_root);
        let loaded = record.load();
        let root = normalize(&library.media_root);
        let recorded = &loaded.snapshot;
        let expected = stored.rows.iter().filter_map(|row| {
            let was_there = !recorded.missing_since.contains_key(&row.path);
            let seen = recorded.seen(row.id, &row.path).filter(|_| was_there)?;
            Some((row.path.clone(), seen.file))
        });
        let Videos { files, unsettled } = list_videos(fs, &root, &expected.collect());
        let rows = stored.rows.iter();
        let mut known = Self {
            volumes: Volumes::of(fs, &root, files.keys()),
            files,
            root,
            rows: rows.map(|row| (row.id, row.path.clone())).collect(),
            missing: Vec::new(),
            stuck: HashSet::new(),
            held: HashSet::new(),
            unsettled,
            lost: HashSet::new(),
            recorded: loaded.snapshot,
            distrust: match loaded.is_damaged {
                true => Some(Distrust::Damaged),
                false => (now < CLOCK_SET).then_some(Distrust::Clock),
            },
            now,
            record,
            removed: removed::list(data_dir, &library.media_root, &stored.taken_back),
        };
        let mut changes = Changes::default();
        let moving = known.hold(&stored.rows);
        // Without any file the whole library is offline.
        if !known.files.is_empty() {
            let mut stored = stored.clone();
            stored.rows.retain(|row| !known.held.contains(&row.id));
            let mut removed = known.removed.clone();
            removed.retain(|movie| {
                !movie
                    .file
                    .is_some_and(|file| moving.contains(&content(&file)))
            });
            let (recorded, files) = (&known.recorded, &known.files);
            (known.missing, changes) =
                find_changes(fs, library, &stored, recorded, files, &removed);
        }
        (known, changes)
    }

    /// Leaves out the files in unsettled folders and all rows whose file may be there. Returns
    /// what these files contain.
    fn hold(&mut self, rows: &[KnownFile]) -> HashSet<Content> {
        if self.unsettled.is_empty() {
            return HashSet::new();
        }
        let is_settled = |path: &str| !self.unsettled.contains(split_path(path).0);
        let files = mem::take(&mut self.files).into_iter();
        let (files, moving): (Files, Files) = files.partition(|(path, _)| is_settled(path));
        let there: HashSet<_> = files.values().map(content).collect();
        let is_held = |row: &&KnownFile| {
            let is_there = match self.recorded.seen(row.id, &row.path) {
                Some(seen) => there.contains(&content(&seen.file)),
                None => files.contains_key(&row.path),
            };
            !is_settled(&row.path) || !is_there
        };
        self.held = rows.iter().filter(is_held).map(|row| row.id).collect();
        tracing::info!(
            "Scan: files in {} folders of {} are being renamed, {} records wait for another scan",
            self.unsettled.len(),
            self.root,
            self.held.len()
        );
        self.files = files;
        moving.values().map(content).collect()
    }

    /// What storaged keeps about a row it removes. `heir` is the path of the row that gets the
    /// progress.
    pub(crate) fn to_remove(&self, row: &KnownFile, heir: Option<&str>) -> RemovedFile {
        RemovedFile {
            id: row.id,
            path: row.path.clone(),
            file: self.recorded.seen(row.id, &row.path).map(|seen| seen.file),
            heir: heir.map(str::to_owned),
        }
    }

    /// Writes down where files are before their rows follow, or a scan that dies in between
    /// would leave rows that nothing is known about.
    pub(crate) fn note_plan(&mut self, changes: &Changes) {
        let moves = changes.merges.iter().chain(&changes.moves);
        let moves = moves.map(|change| (change.id, &change.to));
        let restores = changes.restores.iter().filter_map(|file| {
            let mut removed = self.removed.iter();
            let movie = removed.find(|movie| movie.entry == file.entry)?;
            Some((movie.id, &file.path))
        });
        let mut has_changed = false;
        for (id, path) in moves.chain(restores) {
            if let Some(file) = self.files.get(path) {
                let seen = Seen {
                    path: path.clone(),
                    file: *file,
                    file_system: self.volumes.file_system(&self.root, path),
                    until: None,
                };
                self.recorded.note(id, seen);
                has_changed = true;
            }
        }
        if has_changed {
            self.save(None);
        }
    }

    /// Notes which rows have moved and which were removed. `stuck` are those that should have
    /// and could not.
    pub(crate) fn note_changes(
        &mut self,
        fs: &dyn MediaFs,
        moved: &[MovieMove],
        removed: &HashSet<i64>,
        stuck: Vec<KnownFile>,
    ) {
        let ids = removed.iter().chain(&self.held);
        let lost = ids.filter_map(|id| Some((*id, self.rows.get(id)?)));
        let missing = self.missing.iter().chain(&stuck);
        let lost = lost.chain(missing.map(|row| (row.id, &row.path)));
        let lost = lost.filter_map(|(id, path)| self.recorded.seen(id, path));
        self.lost = lost.map(|seen| content(&seen.file)).collect();

        self.rows.retain(|id, _| !removed.contains(id));
        let mut movers = HashMap::new();
        for change in moved {
            movers.insert(change.to.as_str(), change.id);
            self.rows.insert(change.id, change.to.clone());
        }
        // The rows that were there have been replaced.
        self.rows
            .retain(|id, path| movers.get(path.as_str()).is_none_or(|mover| mover == id));
        self.stuck = stuck.iter().map(|row| row.id).collect();
        let missing = stuck.into_iter().filter(|row| is_missing(fs, &row.path));
        self.missing.extend(missing);
    }

    /// Notes which rows are missing, and since when. This has to be on disk before the scan
    /// adds rows, because later scans could not tell those from the old ones.
    pub(crate) fn note_missing(&mut self, fs: &dyn MediaFs) {
        if self.files.is_empty() {
            return;
        }
        let verdict = judge(fs, self, self.missing.iter());
        let (missing_since, losses) = (verdict.missing_since, verdict.losses);
        let recorded = &mut self.recorded;
        if recorded.missing_since != missing_since || recorded.losses != losses {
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
        has_links: bool,
    ) -> bool {
        if self.files.contains_key(path) {
            return false;
        }
        if self.unsettled.contains(split_path(path).0) {
            return self.rows.values().all(|row| row != path);
        }
        let is_same = |other: &Fingerprint| content(other) == content(file);
        let known = self.files.iter().filter(|(_, known)| is_same(known));
        // Another file may have got the old name by now.
        let has_left = |path: &String| match fs.stat(path) {
            Ok(stat) => !is_same(&fingerprint(&stat)),
            Err(error) => is_not_found(&error),
        };
        let mut removed = self.removed.iter();
        self.lost.contains(&content(file))
            || known.into_iter().any(|(path, known)| {
                // The same file cannot have both names. It must not be recorded for two rows.
                !has_links && known.inode == file.inode || has_left(path)
            })
            || removed.any(|movie| movie.path == path || movie.file.as_ref().is_some_and(is_same))
    }

    /// Whether another file has got this name since the scan started.
    pub(crate) fn is_replaced(&self, fs: &dyn MediaFs, path: &str, file: &Fingerprint) -> bool {
        let Some(before) = self.files.get(path) else {
            return false;
        };
        // A copy that nobody knows makes no difference.
        let is_known = || (self.files.values()).any(|other| instance(other) == instance(file));
        before.inode != file.inode
            && (content(before) != content(file) || is_known())
            && has_fixed_number(fs, path)
    }

    /// Since when the rows that nothing is done about were missing before.
    pub(crate) fn held_since(&self) -> BTreeMap<String, i64> {
        let held = self.held.iter().filter_map(|id| self.rows.get(id));
        let since = |path: &String| {
            let since = self.recorded.missing_since.get(path)?;
            Some((path.clone(), *since))
        };
        held.filter_map(since).collect()
    }

    /// The rows whose file has disappeared since the scan started, to another name or for
    /// good. The next scan finds out.
    pub(crate) fn vanished(&self, fs: &dyn MediaFs, walked: &Files) -> Vec<KnownFile> {
        if self.files.is_empty() {
            return Vec::new();
        }
        let missing = self.missing.iter().map(|row| &row.id);
        let missing: HashSet<_> = missing.chain(&self.held).copied().collect();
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
        // A disk that came or went during the walk counts as well.
        let mut volumes = Volumes::of(fs, &self.root, walked.keys());
        volumes.add(&self.volumes);
        let mut next = Snapshot {
            missing_since: verdict.map_or_else(
                || recorded.missing_since.clone(),
                |verdict| verdict.missing_since.clone(),
            ),
            losses: verdict
                .map_or_else(|| recorded.losses.clone(), |verdict| verdict.losses.clone()),
            ..Snapshot::default()
        };
        let is_open = |id| self.stuck.contains(id) || self.held.contains(id);
        for (id, path) in written {
            let Some(file) = walked.get(path).filter(|_| !is_open(id)) else {
                continue;
            };
            let seen = Seen {
                path: path.clone(),
                // Another file that got the name since then is for the next scan to find out.
                file: *self.files.get(path).unwrap_or(file),
                file_system: volumes.file_system(&self.root, path),
                until: None,
            };
            next.note(*id, seen);
        }
        next.mounts = volumes.mounts;
        for (id, path) in &self.rows {
            if next.movies.contains_key(id) {
                continue;
            }
            let mount = volume_of(&self.root, path, |folder| recorded.mounts.contains(folder));
            next.mounts.extend(recorded.mounts.get(mount).cloned());
        }
        next.remember(recorded, self.now, |id, path| {
            self.rows.get(&id).is_some_and(|row| row == path)
        });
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

pub(crate) fn now() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| i64::try_from(now.as_secs()).unwrap_or(i64::MAX))
}
