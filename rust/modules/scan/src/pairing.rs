//! Finding the files of movies that are no longer where they were (DIFF-111, DIFF-121).
//!
//! The progress, favorites, tags and categories of a movie all hang on the id of its row, so
//! a file that was renamed or moved keeps its row.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use mt_localmeta::{split_path, MediaFs};
use mt_store::queries::scan::KnownFile;
use mt_store::removed::RemovedMovie;
use storage_api::args::{Fingerprint, MovieMove, RemovedFile, RestoredFile};
use storage_api::MAX_MOVES;

use crate::identity::{is_same_movie, Identity};
use crate::known::Stored;
use crate::offline::is_not_found;
use crate::record::{fingerprint, Snapshot};
use crate::walk::Library;

/// Videos by path.
pub(crate) type Files = BTreeMap<String, Fingerprint>;

/// From this size on, equal size and modification time are enough to recognise a copy.
const LARGE: u64 = 1024 * 1024;
const MOVES_AT_ONCE: usize = 1000;

pub(crate) type Content = (u64, i64);

/// What neither a rename nor a copy that keeps the time changes.
pub(crate) fn content(file: &Fingerprint) -> Content {
    (file.size, file.mtime_ns)
}

/// The file itself, among its copies.
pub(crate) fn instance(file: &Fingerprint) -> (Content, u64) {
    (content(file), file.inode)
}

/// What has to happen to the rows before the walk, in this order.
#[derive(Debug, Default)]
pub(crate) struct Changes {
    /// Moves to the path of a row that may stay. Storaged refuses them when that row has more
    /// than what scans write, or both have not. Then it stays and gets the progress.
    pub merges: Vec<MovieMove>,
    /// Rows that make way because their file is gone or has another row, and where the row is
    /// that gets what they have.
    pub displaced: Vec<(KnownFile, Option<String>)>,
    pub moves: Vec<MovieMove>,
    pub restores: Vec<RestoredFile>,
}

/// The rows without a file, and what can be done about them.
///
/// Progress belongs to the content of a file. So a row goes where its file is, whatever else
/// has its old path now, and a row makes way for that of the file at its path. It stays only
/// for a file that was never seen before, or for a version of the same movie that nobody has
/// used under its own name.
pub(crate) fn find_changes(
    fs: &dyn MediaFs,
    library: &Library,
    stored: &Stored,
    recorded: &Snapshot,
    files: &Files,
    removed: &[RemovedMovie],
) -> (Vec<KnownFile>, Changes) {
    let rows = &stored.rows;
    let had = |row: &KnownFile| Some(recorded.seen(row.id, &row.path)?.file);
    let had: Vec<_> = rows.iter().map(had).collect();
    let mut pool = Pool::new(files);
    let mut lots = pool.sort(fs, rows, &had);
    // Of several rows with the same file, one that has something of the user's comes first.
    lots.lost
        .sort_by_key(|lost| !stored.in_use.contains(&rows[lost.index].id));
    let missing = lots.missing;
    let mut found = pool.respelled(rows, &lots.unlisted);
    let lost = pool.same_files(lots.lost, &mut found);
    let is_in_use = |lost: &Lost<'_>| stored.in_use.contains(&rows[lost.index].id);
    let lost = pool.copies(lost, is_in_use, &mut found);

    let owners = Owners::of(rows, recorded, files, removed);
    let displacing = pool.displacing(library, stored, &lost, &found, &owners);
    let is_known = |path: &str| owners.0.contains_key(&content(&files[path]));
    let paths = lost.iter().map(|lost| lost.path);
    let mut in_the_way: HashSet<&str> = paths
        .filter(|path| files.contains_key(*path) && is_known(path))
        .collect();
    in_the_way.extend(missing.iter().map(|row| rows[*row].path.as_str()));
    let mut changes = pool.make_way(library, stored, &lost, &in_the_way, &displacing);

    let leaving = changes.displaced.iter().map(|(row, _)| row.id);
    let mut leaving: HashSet<_> = leaving.collect();
    leaving.extend(changes.merges.iter().map(|change| change.id));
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
    // These rows leave before the others move.
    let comes = changes.moves.iter();
    let comes: HashMap<_, _> = comes.map(|change| (&change.to, &change.from)).collect();
    for (_, heir) in &mut changes.displaced {
        let from = heir.as_ref().and_then(|heir| comes.get(heir));
        *heir = from.map(|from| (*from).clone()).or(heir.take());
    }
    // A row that came here with its file had that already when the other movie was removed.
    let places = |id: &i64| recorded.movies.get(id).map_or(0, Vec::len);
    let moved = pool.settled.iter().filter(|(_, id)| places(id) > 1);
    pool.claimed.extend(moved.map(|(path, _)| *path));
    // An older database that was restored may still have a removed movie.
    let present = rows.iter().zip(&had).map(|(row, had)| {
        let file = had.as_ref().or_else(|| files.get(&row.path));
        (row.id, (row.path.as_str(), file.map(content)))
    });
    let present: HashMap<_, _> = present.collect();
    let is_present = |movie: &RemovedMovie| {
        present.get(&movie.id).is_some_and(|(path, had)| {
            *path == movie.path || had.is_some() && *had == movie.file.as_ref().map(content)
        })
    };
    let is_free = |movie: &RemovedMovie, path: &str| {
        !staying.contains(path)
            && !owners.is_anothers(library, path, &files[path], (movie.id, movie.file.as_ref()))
    };
    let found = find_removed(&mut pool, removed, is_present, is_free);
    let there = lost.iter().filter(|lost| staying.contains(lost.path));
    let there: HashMap<_, _> = there.map(|lost| (lost.path, lost)).collect();
    let restores = found.into_iter().map(|(index, path)| {
        let there = there.get(path).map(|lost| (rows[lost.index].id, *lost));
        restore(library, files, &removed[index], path, there)
    });
    changes.restores = restores.collect();
    let missing = missing.iter().map(|row| &rows[*row]).filter(stays);
    (missing.cloned().collect(), changes)
}

/// The movies that each content belongs or has belonged to, by id and path, and the inode of
/// the file. Those of removed movies and of other databases count as well.
struct Owners<'r>(HashMap<Content, Vec<(i64, &'r str, u64)>>);

impl<'r> Owners<'r> {
    fn of(
        rows: &'r [KnownFile],
        recorded: &'r Snapshot,
        files: &Files,
        removed: &'r [RemovedMovie],
    ) -> Self {
        let places = recorded.movies.iter();
        let places = places.flat_map(|(id, places)| places.iter().map(|place| (*id, place)));
        let places = places.map(|(id, place)| (id, place.path.as_str(), &place.file));
        let unrecorded = rows.iter();
        let unrecorded = unrecorded.filter(|row| recorded.seen(row.id, &row.path).is_none());
        let unrecorded =
            unrecorded.filter_map(|row| Some((row.id, row.path.as_str(), files.get(&row.path)?)));
        let removed = removed.iter();
        let removed =
            removed.filter_map(|movie| Some((movie.id, movie.path.as_str(), movie.file.as_ref()?)));
        let mut owners: HashMap<_, Vec<_>> = HashMap::new();
        for (id, path, file) in places.chain(unrecorded).chain(removed) {
            if file.size > 0 {
                let known = owners.entry(content(file)).or_default();
                known.push((id, path, file.inode));
            }
        }
        Self(owners)
    }

    /// Whether the file that is `now` at `path` is not certain to be a version of the movie
    /// `id` with the file `had`, which was there before. A file that nobody knows is.
    fn is_anothers(
        &self,
        library: &Library,
        path: &str,
        now: &Fingerprint,
        (id, had): (i64, Option<&Fingerprint>),
    ) -> bool {
        let known = |file| self.0.get(&content(file)).into_iter().flatten();
        let is_other = |known: &str| known != path && !is_same_movie(library, known, path);
        let own = had.into_iter().flat_map(known);
        let mut own = own.filter(|(owner, ..)| *owner == id);
        let others = known(now).filter(|(owner, known, inode)| {
            let has_same_name = split_path(known).1 == split_path(path).1;
            *owner != id && (*inode == now.inode || now.size >= LARGE || has_same_name)
        });
        let others: Vec<_> = others.map(|(_, known, _)| *known).collect();
        // This one had the path before the movie came from elsewhere.
        let is_former = others.contains(&path) && own.any(|(_, known, _)| is_other(known));
        is_former || others.into_iter().any(is_other)
    }
}

/// `there` is the row at the path if its own file is gone.
fn restore(
    library: &Library,
    files: &Files,
    movie: &RemovedMovie,
    path: &str,
    there: Option<(i64, &Lost<'_>)>,
) -> RestoredFile {
    let there =
        there.filter(|(_, lost)| movie.is_in_use && is_version(library, files, &movie.path, lost));
    let replaces = there.map(|(id, lost)| RemovedFile {
        id,
        path: path.to_owned(),
        file: Some(lost.file),
        heir: Some(path.to_owned()),
    });
    RestoredFile {
        entry: movie.entry.clone(),
        path: path.to_owned(),
        replaces,
        forget_scraped: is_another_movie(library, &movie.path, path),
    }
}

/// Whether the file that is now at the path of a lost one, and was at `from`, is the same
/// movie.
fn is_version(library: &Library, files: &Files, from: &str, lost: &Lost<'_>) -> bool {
    let is_copy = files.get(lost.path).map(content) == Some(content(&lost.file));
    is_copy || is_same_movie(library, from, lost.path)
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

/// Movies that were removed because their file was gone, and that have one again.
/// `is_present` tells whether the movie has a row nevertheless, and `is_free` whether it may
/// get the new version at a path.
fn find_removed<'a>(
    pool: &mut Pool<'a>,
    removed: &[RemovedMovie],
    is_present: impl Fn(&RemovedMovie) -> bool,
    is_free: impl Fn(&RemovedMovie, &str) -> bool,
) -> Found<'a> {
    let mut found = Vec::new();
    let mut lost = Vec::new();
    let mut by_path: Vec<(usize, &str)> = Vec::new();
    let known = removed.iter().filter_map(|movie| movie.file.as_ref());
    let known: HashSet<_> = known.map(instance).collect();
    // For a file, the latest removal counts of those that kept something of the user's.
    let value = |movie: &RemovedMovie| (movie.is_in_use, !movie.is_progress_given);
    let mut order: Vec<_> = (0..removed.len()).collect();
    order.sort_by_key(|index| Reverse(value(&removed[*index])));
    let (mut files, mut contents) = (HashSet::new(), HashSet::new());
    for index in order {
        let movie = &removed[index];
        if is_present(movie) {
            continue;
        }
        let now = pool.files.get_key_value(&movie.path);
        let Some(file) = movie.file else {
            by_path.extend(now.map(|(path, _)| (index, path.as_str())));
            continue;
        };
        if !files.insert(instance(&file)) {
            continue;
        }
        let is_best = contents.insert(content(&file));
        if movie.is_progress_given && !is_best {
            continue;
        }
        let own = now.filter(|(_, now)| content(now) == content(&file));
        let row = own.and_then(|(path, _)| pool.settled.get(path.as_str()));
        // Storaged keeps the row of another movie when it has something of the user's.
        let is_new = |now| row.is_none() && !known.contains(&instance(now));
        let is_copy = |now| (is_best || movie.is_in_use) && is_new(now);
        let own = own.filter(|(_, now)| now.inode == file.inode || is_copy(now));
        let path = &movie.path;
        let lost_movie = Lost { index, path, file };
        // The scan that brought back the movie of another link has made this row.
        let is_link = |other: &str| other != path && pool.settled.contains_key(other);
        if row.is_some() && !movie.is_in_use && pool.same_file(&lost_movie, is_link).is_some() {
            continue;
        }
        // What another row has is only the same file under the same name. A movie whose
        // progress went to that row must not come back with every copy.
        let has_moved = own.is_none_or(|(_, now)| now.inode != file.inode)
            && pool
                .same_file(&lost_movie, |path| !pool.is_open(path))
                .is_none();
        let other = pool.same_file(&lost_movie, |path| has_moved && pool.is_open(path));
        if let Some(path) = other.or(own.map(|(path, _)| path.as_str())) {
            if pool.claimed.insert(path) {
                found.push((index, path));
            }
        } else if pool.by_content.contains_key(&content(&file)) {
            lost.extend(is_best.then_some(lost_movie));
        } else {
            // A new version takes the place of a file that is nowhere else.
            by_path.extend(now.map(|(path, _)| (index, path.as_str())));
        }
    }
    lost.retain(|lost| pool.alike(lost).all(|path| pool.is_open(path)));
    pool.copies(lost, |lost| removed[lost.index].is_in_use, &mut found);
    let mut is_found: HashSet<usize> = found.iter().map(|(index, _)| *index).collect();
    // The movie that had a path last gets the new version there.
    by_path.sort_unstable();
    for (index, path) in by_path {
        if is_free(&removed[index], path) && !is_found.contains(&index) && pool.claimed.insert(path)
        {
            is_found.insert(index);
            found.push((index, path));
        }
    }
    found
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

/// The lost files by content, without telling hard links apart.
type Inodes = HashMap<Content, HashSet<u64>>;

/// If only one of several copies has something of the user's, the others do not count.
fn inodes(lost: &[Lost<'_>], is_in_use: impl Fn(&Lost<'_>) -> bool) -> Inodes {
    let (mut inodes, mut in_use) = (Inodes::new(), Inodes::new());
    for lost in lost {
        let (content, inode) = instance(&lost.file);
        inodes.entry(content).or_default().insert(inode);
        if is_in_use(lost) {
            in_use.entry(content).or_default().insert(inode);
        }
    }
    in_use.retain(|_, inodes| inodes.len() == 1);
    inodes.extend(in_use);
    inodes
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
            let has_moved = |seen: &Lost<'_>| self.same_file(seen, |_| true).is_some();
            match fs.stat(&row.path) {
                // Something has its old name again, but the listing is what counts.
                Ok(_) if seen.as_ref().is_some_and(has_moved) => lots.lost.extend(seen),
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

    /// The paths of lost movies that have the file of another movie, and whether it is the same
    /// movie nevertheless: then its content decides, too, once it has something of the user's.
    fn displacing<'l>(
        &self,
        library: &Library,
        stored: &Stored,
        lost: &[Lost<'l>],
        found: &Found<'a>,
        owners: &Owners<'_>,
    ) -> HashMap<&'l str, bool> {
        let comes: HashMap<&str, usize> = found.iter().map(|(row, to)| (*to, *row)).collect();
        let mut displacing = HashMap::new();
        for lost in lost {
            let is_version = |from: &str| is_version(library, self.files, from, lost);
            if let Some(row) = comes.get(lost.path).map(|row| &stored.rows[*row]) {
                let is_same = is_version(&row.path);
                if !is_same || stored.in_use.contains(&row.id) {
                    displacing.insert(lost.path, is_same);
                }
            } else if let Some(now) = self.files.get(lost.path) {
                let id = stored.rows[lost.index].id;
                let is_copy = content(now) == content(&lost.file);
                if !is_copy && owners.is_anothers(library, lost.path, now, (id, Some(&lost.file))) {
                    displacing.insert(lost.path, false);
                }
            }
        }
        displacing
    }

    /// Decides about the rows whose file belongs to another row, and those whose path does.
    /// Those at the paths of `displacing` have to leave, and the others that are `in_the_way`
    /// only if their file is somewhere else.
    fn make_way(
        &mut self,
        library: &Library,
        stored: &Stored,
        lost: &[Lost<'_>],
        in_the_way: &HashSet<&str>,
        displacing: &HashMap<&str, bool>,
    ) -> Changes {
        let mut changes = Changes::default();
        let gone = inodes(lost, |lost| {
            stored.in_use.contains(&stored.rows[lost.index].id)
        });
        for lost in lost {
            // A scan that died has added a row for the file, but not yet noted it.
            let has_new_row = self
                .same_file(lost, |path| self.unknown.contains(path))
                .is_some();
            if !has_new_row && !in_the_way.contains(lost.path) {
                continue;
            }
            let row = &stored.rows[lost.index];
            match self.twin(lost, &gone, &stored.in_use) {
                Some(path) if self.claimed.insert(path) => {
                    changes.merges.push(change(library, row, path));
                }
                Some(path) => {
                    let heir = Some(path.to_owned());
                    changes.displaced.push((row.clone(), heir));
                }
                None => {
                    let is_same = displacing.get(lost.path);
                    let heir = |is_same: &bool| is_same.then(|| row.path.clone());
                    let displaced = is_same.map(|is_same| (row.clone(), heir(is_same)));
                    changes.displaced.extend(displaced);
                }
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
    fn copies<'l>(
        &mut self,
        lost: Vec<Lost<'l>>,
        is_in_use: impl Fn(&Lost<'_>) -> bool,
        found: &mut Found<'a>,
    ) -> Vec<Lost<'l>> {
        let gone = inodes(&lost, is_in_use);
        self.claim(lost, found, |pool, lost| {
            pool.copy(lost, &gone, |path| pool.is_open(path))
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

    fn alike(&self, lost: &Lost<'_>) -> impl Iterator<Item = &'a str> + '_ {
        let alike = self.by_content.get(&content(&lost.file));
        alike.into_iter().flatten().copied()
    }

    /// The file has the same inode, size and time. Any of several hard links will do.
    fn same_file(&self, lost: &Lost<'_>, is_wanted: impl Fn(&str) -> bool) -> Option<&'a str> {
        let mut files = self.alike(lost);
        files.find(|path| self.files[*path].inode == lost.file.inode && is_wanted(path))
    }

    /// The file that a movie shares with another one, if possible one whose movie can take over
    /// what this one has.
    fn twin(&self, lost: &Lost<'_>, gone: &Inodes, in_use: &HashSet<i64>) -> Option<&'a str> {
        let is_taken = |path: &str| path != lost.path && !self.is_open(path);
        let has_own = |path: &str| {
            let row = self.settled.get(path);
            row.is_some_and(|id| in_use.contains(id))
        };
        let same = self.alike(lost).filter(|path| {
            let is_link = self.files[*path].inode == lost.file.inode;
            is_link && is_taken(path)
        });
        let same = same.min_by_key(|path| (self.claimed.contains(path), has_own(path)));
        same.or_else(|| self.copy(lost, gone, is_taken))
    }

    /// The file is a copy. Its size and time have to be unique, because some disks give many
    /// files the same time.
    fn copy(
        &self,
        lost: &Lost<'_>,
        gone: &Inodes,
        is_wanted: impl Fn(&str) -> bool,
    ) -> Option<&'a str> {
        let files: Vec<_> = self.alike(lost).filter(|path| is_wanted(path)).collect();
        let inodes: HashSet<u64> = files.iter().map(|path| self.files[*path].inode).collect();
        let gone = &gone[&content(&lost.file)];
        let is_unique = gone.len() == 1 && gone.contains(&lost.file.inode) && inodes.len() == 1;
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
