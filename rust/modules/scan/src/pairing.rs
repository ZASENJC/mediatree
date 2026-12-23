//! Finding the files of movies that are no longer where they were (DIFF-111, DIFF-121).
//!
//! The progress, favorites, tags and categories of a movie all hang on the id of its row, so
//! a file that was renamed or moved keeps its row.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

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

/// The file itself, among its copies.
fn instance(file: &Fingerprint) -> (Content, u64) {
    (content(file), file.inode)
}

/// What has to happen to the rows before the walk, in this order.
#[derive(Debug, Default)]
pub(crate) struct Changes {
    /// Moves to the path of a row that may stay. Storaged refuses them when that row has more
    /// than what scans write, or both have not. Then it stays and gets the progress.
    pub merges: Vec<MovieMove>,
    /// Rows whose file is gone while their path has the file of a row that moves there.
    pub displaced: Vec<KnownFile>,
    pub moves: Vec<MovieMove>,
    /// Rows without a file, and the path of the row that has the same one.
    pub spare: Vec<(KnownFile, String)>,
    pub restores: Vec<RestoredFile>,
}

impl Changes {
    /// The rows that will not be where they are, apart from the moves.
    fn leaving(&self) -> HashSet<i64> {
        let gone = self.spare.iter().map(|(row, _)| row);
        let gone = gone.chain(&self.displaced).map(|row| row.id);
        gone.chain(self.merges.iter().map(|change| change.id))
            .collect()
    }
}

/// The rows without a file, and what can be done about them.
///
/// Progress belongs to the content of a file. So a row goes where its file is, whatever else
/// has its old path now. Only when the content is nowhere to be found, a new file at the
/// same path counts as a better version of the same movie.
pub(crate) fn find_changes(
    fs: &dyn MediaFs,
    library: &Library,
    rows: &[KnownFile],
    recorded: &Snapshot,
    files: &Files,
    removed: &[RemovedMovie],
) -> (Vec<KnownFile>, Changes) {
    let had = |row: &KnownFile| Some(recorded.seen(row.id, &row.path)?.file);
    let had: Vec<_> = rows.iter().map(had).collect();
    let mut pool = Pool::new(files);
    let lots = pool.sort(fs, rows, &had);
    let missing = lots.missing;
    let mut found = pool.respelled(rows, &lots.unlisted);
    let lost = pool.same_files(lots.lost, &mut found);
    let lost = pool.copies(lost, &mut found);

    // The paths where another row could be in the way.
    let paths: HashSet<&str> = lost.iter().map(|lost| lost.path).collect();
    let is_other_episode = |from: &str, to: &str| {
        Identity::of(library, from).is_other_episode(&Identity::of(library, to))
    };
    // A file that was renamed over the old one leaves no other in its place. That is what
    // happens to a better version, so then the row at the path may stay.
    let movers = found
        .iter()
        .filter(|(_, to)| paths.contains(to))
        .filter(|(row, to)| !missing.contains(row) || is_other_episode(&rows[*row].path, to));
    let mut displacing: HashSet<&str> = movers.map(|(_, to)| *to).collect();
    let mut returning = pool.returning(removed);
    returning.retain(|(_, to)| paths.contains(to));
    let other_episodes = returning
        .iter()
        .filter(|(from, to)| is_other_episode(from, to));
    displacing.extend(other_episodes.map(|(_, to)| *to));
    // Rows that are only in the way when their own file is somewhere else.
    let returning = returning.iter().map(|(_, to)| *to);
    let mut in_the_way: HashSet<&str> = displacing.iter().copied().chain(returning).collect();
    in_the_way.extend(missing.iter().map(|row| rows[*row].path.as_str()));
    let mut changes = pool.make_way(library, rows, &lost, &in_the_way, &displacing);

    let mut leaving = changes.leaving();
    leaving.extend(found.iter().map(|(row, _)| rows[*row].id));
    let stays = |row: &&KnownFile| !leaving.contains(&row.id);
    let staying = rows.iter().filter(stays).map(|row| row.path.as_str());
    let staying: HashSet<&str> = staying.collect();
    for (row, to) in found {
        let moves = if staying.contains(to) {
            &mut changes.merges
        } else {
            &mut changes.moves
        };
        moves.push(change(library, &rows[row], to));
    }
    // A row that came here with its file had that already when the other movie was removed.
    let places = |id: &i64| recorded.movies.get(id).map_or(0, Vec::len);
    let moved = pool.settled.iter().filter(|(_, id)| places(id) > 1);
    pool.claimed.extend(moved.map(|(path, _)| *path));
    let had = had.iter().flatten().map(content).collect();
    changes.restores = find_removed(library, &mut pool, removed, &staying, had);
    let missing = missing.iter().map(|row| &rows[*row]).filter(stays);
    (missing.cloned().collect(), changes)
}

fn change(library: &Library, row: &KnownFile, to: &str) -> MovieMove {
    MovieMove {
        id: row.id,
        from: row.path.clone(),
        to: to.to_owned(),
        forget_scraped: is_another_movie(library, &row.path, to),
    }
}

/// The rows that are not settled. Numbers are places in the list of rows.
#[derive(Default)]
struct Lots<'r> {
    /// Rows without a file at their path.
    missing: BTreeSet<usize>,
    /// Those of the missing ones whose file is known, and those whose path has another file
    /// now.
    lost: Vec<Lost<'r>>,
    /// Files that are not listed under this name, and their inode.
    unlisted: Vec<(usize, u64)>,
}

/// Movies that were removed because their file was gone, and that have one again. Paths in
/// `occupied` have a row, and `had` is what rows had.
fn find_removed(
    library: &Library,
    pool: &mut Pool<'_>,
    removed: &[RemovedMovie],
    occupied: &HashSet<&str>,
    mut had: HashSet<Content>,
) -> Vec<RestoredFile> {
    let mut found = Vec::new();
    let mut lost = Vec::new();
    let mut by_path: Vec<(usize, &str)> = Vec::new();
    let known = removed.iter().filter_map(|movie| movie.file.as_ref());
    let known: HashSet<_> = known.map(instance).collect();
    // The latest removal comes first, and is the one that counts for a file.
    let mut files = HashSet::new();
    for (index, movie) in removed.iter().enumerate() {
        let now = pool.files.get_key_value(&movie.path);
        let Some(file) = movie.file else {
            by_path.extend(now.map(|(path, _)| (index, path.as_str())));
            continue;
        };
        had.insert(content(&file));
        if !files.insert(instance(&file)) {
            continue;
        }
        let own = now.filter(|(_, now)| content(now) == content(&file));
        let row = own.and_then(|(path, _)| pool.settled.get(path.as_str()));
        if row == Some(&movie.id) {
            // Which happens when an older database was restored.
            continue;
        }
        // Storaged keeps the row of another movie when it has something of the user's.
        let is_copy = |now| row.is_none() && !known.contains(&instance(now));
        let own = own.filter(|(_, now)| now.inode == file.inode || is_copy(now));
        let path = &movie.path;
        let movie = Lost { index, path, file };
        // What another row has is only the same file under the same name. A movie whose
        // progress went to that row must not come back with every copy.
        let has_moved = own.is_none_or(|(_, now)| now.inode != file.inode)
            && pool.same_file(&movie, |path| !pool.is_open(path)).is_none();
        let other = pool.same_file(&movie, |path| has_moved && pool.is_open(path));
        if let Some(path) = other.or(own.map(|(path, _)| path.as_str())) {
            if pool.claimed.insert(path) {
                found.push((index, path));
            }
        } else if pool.by_content.contains_key(&content(&file)) {
            lost.push(movie);
        } else {
            // A new version takes the place of a file that is nowhere else.
            by_path.extend(now.map(|(path, _)| (index, path.as_str())));
        }
    }
    lost.retain(|lost| pool.alike(lost).all(|path| pool.is_open(path)));
    pool.copies(lost, &mut found);
    let mut is_found: HashSet<usize> = found.iter().map(|(index, _)| *index).collect();
    for (index, path) in by_path {
        // The file must not be known as that of another movie.
        let is_free = !occupied.contains(path) && !had.contains(&content(&pool.files[path]));
        if is_free && !is_found.contains(&index) && pool.claimed.insert(path) {
            is_found.insert(index);
            found.push((index, path));
        }
    }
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
    path: &'a str,
    file: Fingerprint,
}

fn count(lost: &[Lost<'_>]) -> HashMap<Content, usize> {
    let mut counts = HashMap::new();
    for lost in lost {
        *counts.entry(content(&lost.file)).or_default() += 1;
    }
    counts
}

/// The files a movie may have gone to.
struct Pool<'a> {
    files: &'a Files,
    /// Without empty files, which all look the same.
    by_content: HashMap<Content, Vec<&'a str>>,
    /// The files that belong to a row.
    settled: HashMap<&'a str, i64>,
    /// Those of them that nothing was recorded about.
    unknown: HashSet<&'a str>,
    /// Those that a movie has gone to.
    claimed: HashSet<&'a str>,
}

type Found<'a> = Vec<(usize, &'a str)>;

impl<'a> Pool<'a> {
    fn new(files: &'a Files) -> Self {
        let mut by_content: HashMap<_, Vec<_>> = HashMap::new();
        for (path, file) in files.iter().filter(|(_, file)| file.size > 0) {
            by_content
                .entry(content(file))
                .or_default()
                .push(path.as_str());
        }
        Self {
            files,
            by_content,
            settled: HashMap::new(),
            unknown: HashSet::new(),
            claimed: HashSet::new(),
        }
    }

    /// Settles the rows whose path has the file it had, or one that was never seen before.
    fn sort<'r>(
        &mut self,
        fs: &dyn MediaFs,
        rows: &'r [KnownFile],
        had: &[Option<Fingerprint>],
    ) -> Lots<'r> {
        let mut lots = Lots::default();
        let all: HashSet<_> = had.iter().flatten().map(instance).collect();
        for (index, (row, had)) in rows.iter().zip(had).enumerate() {
            let path = row.path.as_str();
            let seen = had.map(|file| Lost { index, path, file });
            if let Some((path, now)) = self.files.get_key_value(&row.path) {
                // One copy may have taken the name of another.
                let has_left = |seen: &Lost<'_>| {
                    let is_other = seen.file.inode != now.inode;
                    content(&seen.file) != content(now)
                        || is_other && all.contains(&instance(now))
                        || is_other && self.same_file(seen, |_| true).is_some()
                };
                let is_known = seen.is_some();
                if let Some(seen) = seen.filter(has_left) {
                    lots.lost.push(seen);
                    continue;
                }
                self.settled.insert(path, row.id);
                self.unknown.extend((!is_known).then_some(path.as_str()));
                continue;
            }
            match fs.stat(&row.path) {
                Ok(stat) => lots.unlisted.push((index, fingerprint(&stat).inode)),
                Err(error) if is_not_found(&error) => {
                    lots.missing.insert(index);
                    lots.lost.extend(seen);
                }
                Err(_) => {}
            }
        }
        lots
    }

    /// Decides about the rows whose file belongs to another row, and those whose path does.
    /// All of `displacing` have to leave, and the others in `in_the_way` only if their file is
    /// somewhere else.
    fn make_way(
        &mut self,
        library: &Library,
        rows: &[KnownFile],
        lost: &[Lost<'_>],
        in_the_way: &HashSet<&str>,
        displacing: &HashSet<&str>,
    ) -> Changes {
        let mut changes = Changes::default();
        let counts = count(lost);
        for lost in lost {
            let is_displaced = displacing.contains(lost.path);
            // A scan that died has added a row for the file, but not yet noted it.
            let has_new_row = self
                .same_file(lost, |path| self.unknown.contains(path))
                .is_some();
            if !has_new_row && !in_the_way.contains(lost.path) {
                continue;
            }
            let row = &rows[lost.index];
            match self.twin(lost, &counts, |path| !self.is_open(path)) {
                Some(path) if self.claimed.insert(path) => {
                    changes.merges.push(change(library, row, path));
                }
                Some(path) if !is_displaced => changes.spare.push((row.clone(), path.to_owned())),
                _ if is_displaced => changes.displaced.push(row.clone()),
                _ => {}
            }
        }
        changes
    }

    fn is_open(&self, path: &str) -> bool {
        !self.settled.contains_key(path) && !self.claimed.contains(path)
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

    /// Finds renamed files, and returns the movies that are left.
    fn same_files<'l>(&mut self, lost: Vec<Lost<'l>>, found: &mut Found<'a>) -> Vec<Lost<'l>> {
        self.claim(lost, found, |pool, lost| {
            pool.same_file(lost, |path| pool.is_open(path))
        })
    }

    /// Finds files that were moved to another disk.
    fn copies<'l>(&mut self, lost: Vec<Lost<'l>>, found: &mut Found<'a>) -> Vec<Lost<'l>> {
        let counts = count(&lost);
        self.claim(lost, found, |pool, lost| {
            pool.copy(lost, &counts, |path| pool.is_open(path))
        })
    }

    fn claim<'l>(
        &mut self,
        lost: Vec<Lost<'l>>,
        found: &mut Found<'a>,
        find: impl Fn(&Self, &Lost<'l>) -> Option<&'a str>,
    ) -> Vec<Lost<'l>> {
        let mut rest = Vec::new();
        for lost in lost {
            if let Some(path) = find(self, &lost) {
                self.claimed.insert(path);
                found.push((lost.index, path));
            } else {
                rest.push(lost);
            }
        }
        rest
    }

    /// Where files of removed movies were, and where they are now.
    fn returning<'r>(&self, removed: &'r [RemovedMovie]) -> Vec<(&'r str, &'a str)> {
        let mut files = HashSet::new();
        let removed = removed.iter().enumerate().filter_map(|(index, movie)| {
            let (path, file) = (movie.path.as_str(), movie.file?);
            files
                .insert(instance(&file))
                .then_some(Lost { index, path, file })
        });
        let now = |lost: Lost<'r>| {
            let path = self.same_file(&lost, |path| self.is_open(path))?;
            Some((lost.path, path))
        };
        removed.filter_map(now).collect()
    }

    fn alike(&self, lost: &Lost<'_>) -> impl Iterator<Item = &'a str> + '_ {
        let alike = self.by_content.get(&content(&lost.file));
        alike.into_iter().flatten().copied()
    }

    /// The file has the same inode, size and time. Any of several hard links will do.
    fn same_file(&self, lost: &Lost<'_>, is_wanted: impl Fn(&str) -> bool) -> Option<&'a str> {
        let mut files = self.alike(lost);
        files.find(|path| self.files[*path].inode == lost.file.inode && is_wanted(path))
    }

    /// The file that a movie shares with another one.
    fn twin(
        &self,
        lost: &Lost<'_>,
        counts: &HashMap<Content, usize>,
        is_wanted: impl Fn(&str) -> bool,
    ) -> Option<&'a str> {
        let same = self.same_file(lost, &is_wanted);
        same.or_else(|| self.copy(lost, counts, is_wanted))
    }

    /// The file is a copy. Its size and time have to be unique, because some disks give many
    /// files the same time.
    fn copy(
        &self,
        lost: &Lost<'_>,
        counts: &HashMap<Content, usize>,
        is_wanted: impl Fn(&str) -> bool,
    ) -> Option<&'a str> {
        let files: Vec<_> = self.alike(lost).filter(|path| is_wanted(path)).collect();
        let inodes: HashSet<u64> = files.iter().map(|path| self.files[*path].inode).collect();
        let is_unique = counts.get(&content(&lost.file)) == Some(&1) && inodes.len() == 1;
        let path = files.first().copied().filter(|_| is_unique)?;
        let has_same_name = split_path(path).1 == split_path(lost.path).1;
        (lost.file.size >= LARGE || has_same_name).then_some(path)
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
