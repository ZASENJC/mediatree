//! Finding the files of movies that are no longer where they were (DIFF-111, DIFF-121).
//!
//! The progress, favorites, tags and categories of a movie all hang on the id of its row, so
//! a file that was renamed or moved keeps its row.

use std::collections::{BTreeMap, HashMap, HashSet};

use mt_localmeta::{split_path, MediaFs};
use mt_store::queries::scan::KnownFile;
use mt_store::removed::RemovedMovie;
use storage_api::args::{Fingerprint, MovieMove, RestoredFile};
use storage_api::MAX_MOVES;

use crate::identity::Identity;
use crate::offline::is_not_found;
use crate::record::{fingerprint, Snapshot};
use crate::walk::Library;

/// Videos by path.
pub(crate) type Files = BTreeMap<String, Fingerprint>;

/// From this size on, equal size and modification time are enough to recognise a copy.
const LARGE: u64 = 1024 * 1024;
const MOVES_AT_ONCE: usize = 1000;

type Content = (u64, i64);

/// What neither a rename nor a copy that keeps the time changes.
pub(crate) fn content(file: &Fingerprint) -> Content {
    (file.size, file.mtime_ns)
}

/// What has to happen to the rows before the walk, in this order.
#[derive(Debug, Default)]
pub(crate) struct Changes {
    /// Rows whose file is gone while their path has the file of another row.
    pub displaced: Vec<KnownFile>,
    pub moves: Vec<MovieMove>,
    pub restores: Vec<RestoredFile>,
}

/// The rows without a file at their path, and what can be done about them.
pub(crate) fn find_changes(
    fs: &dyn MediaFs,
    library: &Library,
    rows: &[KnownFile],
    recorded: &Snapshot,
    files: &Files,
    removed: &[RemovedMovie],
) -> (Vec<KnownFile>, Changes) {
    let state = State::of(fs, rows, recorded, files);
    let mut pool = Pool::new(files, rows);
    pool.changed = state.changed.iter().map(|(lost, _)| lost.path).collect();
    let mut found = pool.respelled(rows, &state.unlisted);
    let mut lost = state.lost;
    lost.extend(shifted(state.changed, rows, recorded));
    let lost = pool.same_files(lost, &mut found);
    let lost = pool.copies(lost, &mut found);
    let displaced = lost
        .iter()
        .filter(|lost| pool.claimed.contains(lost.path))
        .map(|lost| rows[lost.index].clone());
    let displaced = displaced.collect();

    let gone: HashSet<usize> = found.iter().map(|(index, _)| *index).collect();
    for index in &gone {
        pool.owners.remove(rows[*index].path.as_str());
    }
    let missing = state.missing.into_iter();
    let missing = missing.filter(|index| !gone.contains(index));
    let missing = missing.map(|index| rows[index].clone()).collect();
    let moves = found.into_iter().map(|(index, to)| MovieMove {
        id: rows[index].id,
        from: rows[index].path.clone(),
        to: to.to_owned(),
        forget_scraped: is_another_movie(library, &rows[index].path, to),
    });
    let changes = Changes {
        displaced,
        moves: moves.collect(),
        restores: find_removed(library, &mut pool, removed),
    };
    (missing, changes)
}

/// What has become of the files that rows had. Numbers are places in the list of rows.
#[derive(Default)]
struct State<'a> {
    missing: Vec<usize>,
    /// Those of the missing ones that the last scan has seen.
    lost: Vec<Lost<'a>>,
    /// Movies whose path has another file now, and its content.
    changed: Vec<(Lost<'a>, Content)>,
    /// Files that are not listed under this name, and their inode.
    unlisted: Vec<(usize, u64)>,
}

impl<'a> State<'a> {
    fn of(fs: &dyn MediaFs, rows: &'a [KnownFile], recorded: &Snapshot, files: &Files) -> Self {
        let mut state = Self::default();
        for (index, row) in rows.iter().enumerate() {
            let seen = recorded.movies.get(&row.id).map(|seen| Lost {
                index,
                id: Some(row.id),
                path: &row.path,
                file: seen.file,
            });
            if let Some(now) = files.get(&row.path) {
                let changed = seen.filter(|seen| content(&seen.file) != content(now));
                state
                    .changed
                    .extend(changed.map(|seen| (seen, content(now))));
                continue;
            }
            match fs.stat(&row.path) {
                Ok(stat) => state.unlisted.push((index, fingerprint(&stat).inode)),
                Err(error) if is_not_found(&error) => {
                    state.missing.push(index);
                    state.lost.extend(seen);
                }
                Err(_) => {}
            }
        }
        state
    }
}

/// A row whose path has another file now belongs to a better version of the same movie, unless
/// files have swapped or shifted their names. Returns the movies of the latter.
fn shifted<'a>(
    changed: Vec<(Lost<'a>, Content)>,
    rows: &[KnownFile],
    recorded: &Snapshot,
) -> impl Iterator<Item = Lost<'a>> {
    let seen = rows.iter().filter_map(|row| recorded.movies.get(&row.id));
    let had: HashSet<Content> = seen.map(|seen| content(&seen.file)).collect();
    let taken_over: HashSet<Content> = changed.iter().map(|(_, now)| *now).collect();
    let changed = changed.into_iter();
    changed
        .filter(move |(lost, now)| had.contains(now) || taken_over.contains(&content(&lost.file)))
        .map(|(lost, _)| lost)
}

/// Movies that were removed because their file was gone, and that have one again.
fn find_removed(
    library: &Library,
    pool: &mut Pool<'_>,
    removed: &[RemovedMovie],
) -> Vec<RestoredFile> {
    let mut found = Vec::new();
    let mut lost = Vec::new();
    let mut by_path: Vec<(usize, &str)> = Vec::new();
    // The latest removal comes first.
    let mut files = HashSet::new();
    for (index, movie) in removed.iter().enumerate() {
        let now = pool.files.get_key_value(&movie.path);
        if let (Some((path, now)), Some(file)) = (now, &movie.file) {
            // A row may have come back with an older database. Storaged keeps it when it has
            // something of the user's.
            if content(now) == content(file) {
                if pool.claimed.insert(path) {
                    found.push((index, path.as_str()));
                }
                continue;
            }
        }
        by_path.extend(now.map(|(path, _)| (index, path.as_str())));
        if let Some(file) = movie
            .file
            .filter(|file| files.insert((&movie.path, content(file))))
        {
            lost.push(Lost {
                index,
                id: None,
                path: &movie.path,
                file,
            });
        }
    }
    let mut lost = pool.same_files(lost, &mut found);
    for (index, path) in by_path {
        let is_found = found.iter().any(|(found, _)| *found == index);
        // Whatever row there is belongs to this file more than the name does.
        let is_free = !pool.owners.contains_key(path) && !pool.claimed.contains(path);
        if !is_found && is_free {
            pool.claimed.insert(path);
            found.push((index, path));
            lost.retain(|lost| lost.index != index);
        }
    }
    pool.copies(lost, &mut found);
    let restores = found.into_iter().map(|(index, path)| RestoredFile {
        entry: removed[index].entry.clone(),
        path: path.to_owned(),
        forget_scraped: is_another_movie(library, &removed[index].path, path),
    });
    restores.collect()
}

/// Whether scraping would look for something else.
fn is_another_movie(library: &Library, from: &str, to: &str) -> bool {
    Identity::of(library, from) != Identity::of(library, to)
}

/// A movie and the file it had.
struct Lost<'a> {
    /// In the list it comes from.
    index: usize,
    /// `None` when it has no row.
    id: Option<i64>,
    path: &'a str,
    file: Fingerprint,
}

/// The files a movie may have gone to.
struct Pool<'a> {
    files: &'a Files,
    /// The row at the path of a file.
    owners: HashMap<&'a str, i64>,
    /// Paths whose row had another file before.
    changed: HashSet<&'a str>,
    claimed: HashSet<&'a str>,
}

type Found<'a> = Vec<(usize, &'a str)>;

impl<'a> Pool<'a> {
    fn new(files: &'a Files, rows: &'a [KnownFile]) -> Self {
        let owners = rows.iter().map(|row| (row.path.as_str(), row.id));
        Self {
            files,
            owners: owners.collect(),
            changed: HashSet::new(),
            claimed: HashSet::new(),
        }
    }

    /// Whether the movie `id` may take over the file. That of a newer row is a copy the scan
    /// has met before the original was gone.
    fn is_open(&self, path: &str, id: Option<i64>) -> bool {
        let is_free = match self.owners.get(path) {
            None => true,
            Some(owner) if self.changed.contains(path) => Some(*owner) != id,
            Some(owner) => id.is_some_and(|id| id < *owner),
        };
        is_free && !self.claimed.contains(path)
    }

    /// Rows whose path is spelled differently than the file, on a disk that ignores case.
    fn respelled(&mut self, rows: &[KnownFile], unlisted: &[(usize, u64)]) -> Found<'a> {
        if unlisted.is_empty() {
            return Vec::new();
        }
        let files = self.files.iter();
        let by_name: HashMap<String, (&'a str, u64)> = files
            .map(|(path, file)| (path.to_lowercase(), (path.as_str(), file.inode)))
            .collect();
        let mut found = Vec::new();
        for (index, inode) in unlisted {
            let name = rows[*index].path.to_lowercase();
            if let Some((path, _)) = by_name.get(&name).filter(|(_, other)| other == inode) {
                self.claimed.insert(path);
                found.push((*index, *path));
            }
        }
        found
    }

    /// Finds renamed files by inode, size and time, and returns the movies that are left.
    /// Hard links are the same file, so any of them will do.
    fn same_files<'l>(&mut self, lost: Vec<Lost<'l>>, found: &mut Found<'a>) -> Vec<Lost<'l>> {
        let by_content = self.by_content(&lost);
        let mut rest = Vec::new();
        for lost in lost {
            let files = by_content.get(&content(&lost.file)).into_iter().flatten();
            let same = files
                .copied()
                .filter(|path| self.files[*path].inode == lost.file.inode)
                .filter(|path| self.is_open(path, lost.id));
            match same.min_by_key(|path| self.is_merge(path)) {
                Some(path) => {
                    self.claimed.insert(path);
                    found.push((lost.index, path));
                }
                None => rest.push(lost),
            }
        }
        rest
    }

    /// Finds files that were moved to another disk. Size and time have to be unique, because
    /// some disks give many files the same time.
    fn copies<'l>(&mut self, lost: Vec<Lost<'l>>, found: &mut Found<'a>) -> Vec<Lost<'l>> {
        let by_content = self.by_content(&lost);
        let mut counts: HashMap<Content, usize> = HashMap::new();
        for lost in &lost {
            *counts.entry(content(&lost.file)).or_default() += 1;
        }
        let mut rest = Vec::new();
        for lost in lost {
            let key = content(&lost.file);
            let files = by_content.get(&key).into_iter().flatten();
            let open: Vec<&'a str> = files
                .copied()
                .filter(|path| self.is_open(path, lost.id))
                .collect();
            let inodes: HashSet<u64> = open.iter().map(|path| self.files[*path].inode).collect();
            let path = open.first().copied().filter(|path| {
                let has_same_name = split_path(path).1 == split_path(lost.path).1;
                counts[&key] == 1 && inodes.len() == 1 && (key.0 >= LARGE || has_same_name)
            });
            match path {
                Some(path) => {
                    self.claimed.insert(path);
                    found.push((lost.index, path));
                }
                None => rest.push(lost),
            }
        }
        rest
    }

    fn is_merge(&self, path: &str) -> bool {
        self.owners.contains_key(path) && !self.changed.contains(path)
    }

    /// The files that look like one of the lost ones. Empty files all look the same.
    fn by_content(&self, lost: &[Lost<'_>]) -> HashMap<Content, Vec<&'a str>> {
        let mut paths: HashMap<_, Vec<_>> = lost
            .iter()
            .filter(|lost| lost.file.size > 0)
            .map(|lost| (content(&lost.file), Vec::new()))
            .collect();
        if !paths.is_empty() {
            for (path, file) in self.files {
                if let Some(paths) = paths.get_mut(&content(file)) {
                    paths.push(path.as_str());
                }
            }
        }
        paths
    }
}

/// Splits the moves into requests. One that needs the path of another comes after it, or in
/// the same request when they form a circle.
pub(crate) fn requests(moves: &[MovieMove]) -> Vec<Vec<MovieMove>> {
    let by_origin: HashMap<&str, usize> = moves
        .iter()
        .enumerate()
        .map(|(index, change)| (change.from.as_str(), index))
        .collect();
    let mut is_placed = vec![false; moves.len()];
    let mut requests = vec![Vec::new()];
    for start in 0..moves.len() {
        let mut chain = Vec::new();
        let mut next = Some(start);
        while let Some(index) = next.filter(|index| !is_placed[*index]) {
            is_placed[index] = true;
            chain.push(index);
            next = by_origin.get(moves[index].to.as_str()).copied();
        }
        let is_circle = chain.len() > 1 && next == Some(start);
        if is_circle && chain.len() > MAX_MOVES {
            tracing::warn!("Scan: {} files swapped their names, too many", chain.len());
            continue;
        }
        let units = if is_circle { chain.len() } else { 1 };
        chain.reverse();
        for unit in chain.chunks(units.max(1)) {
            let last = requests.last().map_or(0, Vec::len);
            if last > 0 && last + unit.len() > MOVES_AT_ONCE {
                requests.push(Vec::new());
            }
            if let Some(request) = requests.last_mut() {
                request.extend(unit.iter().map(|index| moves[*index].clone()));
            }
        }
    }
    requests.retain(|request| !request.is_empty());
    requests
}
