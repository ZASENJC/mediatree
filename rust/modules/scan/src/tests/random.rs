//! Random changes to a library: as long as the content of a file is there, so is its
//! progress, and no other file has it (DIFF-111).

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use super::home::{copy, Home};
use super::run::{data_dir, Backup};
use super::text;
use crate::record::Record;

type Names = [&'static str; 7];
/// Some names stand for the same film or episode.
const FILMS: Names = ["a", "b", "c", "x/a", "x/b", "y/a", "y/c"];
const EPISODES: Names = [
    "Lost S01E01",
    "Lost S01E02",
    "Lost S01E03",
    "x/Lost S01E01",
    "x/Lost S01E02",
    "y/Lost S01E01",
    "y/Lost S01E03",
];

/// The length of a file, which is different for each content, and its inode.
type Instance = (u64, u64);

pub(super) struct Random(pub u64);

impl Random {
    /// xorshift64*
    pub fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as usize % limit
    }

    fn pick<'a, T>(&mut self, from: &'a [T]) -> Option<&'a T> {
        (!from.is_empty()).then(|| &from[self.below(from.len())])
    }
}

/// What the rows should say.
#[derive(Clone, Default)]
struct Known {
    /// The file each progress belongs to.
    owners: BTreeMap<u64, Instance>,
    /// The name of that file.
    places: BTreeMap<u64, &'static str>,
    /// What is only in the archive: every file it could belong to has other progress.
    given_up: HashSet<u64>,
    /// What the archive of a later database may have.
    optional: HashSet<u64>,
    /// What another version has got.
    renewed: HashSet<u64>,
    /// The content that each tag belongs to.
    tags: BTreeMap<u64, u64>,
    /// What no row has. It does not go to a copy that has a row by then.
    put_away: HashSet<u64>,
}

struct World {
    all: Names,
    home: Home,
    random: Random,
    contents: u64,
    progress: u64,
    known: Known,
    /// The files at the last [`World::check`], and those that an interrupted scan has added.
    before: BTreeSet<(&'static str, Instance)>,
    /// The files when a scan started, because they may get other names while it runs.
    started: BTreeSet<(&'static str, Instance)>,
    /// All files that scans have seen.
    seen: HashSet<Instance>,
    /// The names that each content had, without folders.
    names: BTreeMap<u64, BTreeSet<&'static str>>,
    /// The tags that each content has got. Those of other databases count as well.
    tagged: HashSet<(u64, u64)>,
    has_restored: bool,
    /// The contents that several files had at once. Any of them may have the tags.
    shared: HashSet<u64>,
    /// The content that each movie had last under each name, which is all that is recorded.
    last: BTreeMap<(i64, &'static str), u64>,
    /// Contents whose place another one has taken. Only the archive may still know them.
    replaced: HashSet<u64>,
    saved: Option<(Backup, Known, BTreeMap<&'static str, Instance>)>,
    is_restored: bool,
    /// The files that no scan had seen before the last [`World::check`].
    new: HashSet<Instance>,
    parked: Vec<String>,
    log: Vec<String>,
}

impl World {
    async fn new(seed: u64) -> Self {
        let mut world = Self {
            all: if seed % 4 < 2 { FILMS } else { EPISODES },
            home: Home::with(&[]),
            random: Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1),
            contents: 0,
            progress: 0,
            known: Known::default(),
            before: BTreeSet::new(),
            started: BTreeSet::new(),
            seen: HashSet::new(),
            names: BTreeMap::new(),
            tagged: HashSet::new(),
            has_restored: false,
            shared: HashSet::new(),
            last: BTreeMap::new(),
            replaced: HashSet::new(),
            saved: None,
            is_restored: false,
            new: HashSet::new(),
            parked: Vec::new(),
            log: Vec::new(),
        };
        // Without any file the library would count as offline.
        world.write("stays");
        for name in world.all.into_iter().take(4) {
            world.write(name);
        }
        world.scan(None).await;
        world.check().unwrap();
        for name in world.all.into_iter().take(3) {
            world.watch(name);
        }
        world
    }

    fn write(&mut self, name: &str) {
        self.contents += 1;
        let _ = fs::remove_file(self.path(name));
        self.home.write_large(&format!("{name}.mkv"), self.contents);
    }

    fn path(&self, name: &str) -> std::path::PathBuf {
        self.home.media.join(format!("{name}.mkv"))
    }

    fn files(&self) -> Vec<&'static str> {
        let names = self.all.into_iter();
        names.filter(|name| self.path(name).exists()).collect()
    }

    fn instances(&self) -> BTreeMap<&'static str, Instance> {
        let files = self.files().into_iter();
        files.map(|name| (name, self.instance(name))).collect()
    }

    fn instance(&self, name: &str) -> Instance {
        let file = fs::metadata(self.path(name)).unwrap();
        (file.len(), file.ino())
    }

    fn watch(&mut self, name: &'static str) {
        let instance = self.instance(name);
        self.progress += 1;
        self.home.edit(&format!("{name}.mkv"), |movie| {
            if let Some(old) = movie.progress.replace(self.progress) {
                self.known.given_up.insert(old);
            }
        });
        self.known.owners.insert(self.progress, instance);
        self.known.places.insert(self.progress, name);
    }

    fn tag(&mut self, name: &'static str) {
        let (content, _) = self.instance(name);
        self.progress += 1;
        let tag = self.progress;
        self.home.edit(&format!("{name}.mkv"), |movie| {
            movie.tags.insert(tag);
        });
        self.known.tags.insert(tag, content);
        self.tagged.insert((tag, content));
        self.log.push(format!("tag {name}: {tag}"));
    }

    /// Something a user does between two scans.
    fn change(&mut self) {
        let files = self.files();
        let (Some(from), Some(other)) = (self.random.pick(&files), self.random.pick(&files)) else {
            self.write(self.all[0]);
            return;
        };
        let (from, other) = (*from, *other);
        let to = self.all[self.random.below(self.all.len())];
        let name = |name: &str| format!("{name}.mkv");
        let action = self.random.below(13);
        self.log.push(format!("{action} {from} {other} {to}"));
        match action {
            // Over another file as well.
            0..=2 => self.home.rename(&name(from), &name(to)),
            3 if from != other => {
                self.home.rename(&name(from), "swapping");
                self.home.rename(&name(other), &name(from));
                self.home.rename("swapping", &name(other));
            }
            4 => shift(&self.home.media, &files),
            5 => self.write(to),
            6 | 7 if from != to => {
                let _ = fs::remove_file(self.path(to));
                copy(&self.home, &name(from), &name(to));
                if action == 7 {
                    fs::remove_file(self.path(from)).unwrap();
                }
            }
            8 => fs::remove_file(self.path(from)).unwrap(),
            12 if from != to => {
                let _ = fs::remove_file(self.path(to));
                fs::create_dir_all(self.path(to).parent().unwrap()).unwrap();
                fs::hard_link(self.path(from), self.path(to)).unwrap();
            }
            9 => {
                let parked = format!("{}.parked", self.log.len());
                let folder = self.home.media.with_file_name("parked");
                fs::create_dir_all(&folder).unwrap();
                fs::rename(self.path(from), folder.join(&parked)).unwrap();
                self.parked.push(parked);
            }
            10 if !self.parked.is_empty() => {
                let parked = self.random.below(self.parked.len());
                let parked = self.parked.remove(parked);
                let parked = self.home.media.with_file_name("parked").join(parked);
                fs::create_dir_all(self.path(to).parent().unwrap()).unwrap();
                fs::rename(parked, self.path(to)).unwrap();
            }
            _ => {
                let title = format!("title of {from}");
                if self.home.rows().contains_key(&name(from)) {
                    self.home
                        .edit(&name(from), |movie| movie.title = Some(title));
                }
            }
        }
    }

    /// Has files get other names while the next scan lists them, or after it has done so.
    fn rename_during_scan(&mut self) {
        let files = self.files();
        let mut pick = || self.random.pick(&files).copied();
        let (Some(one), Some(other), Some(looked_at)) = (pick(), pick(), pick()) else {
            return;
        };
        let free = self.all.into_iter().filter(|name| !files.contains(name));
        let free = self.random.pick(&free.collect::<Vec<_>>()).copied();
        let (kind, is_listed) = (self.random.below(3), self.random.below(2) == 0);
        self.log.push(format!(
            "{one} {other} {free:?} during the scan, kind {kind}, listed {is_listed}, {looked_at}"
        ));
        let media = self.home.media.clone();
        let (one, other) = (self.path(one), self.path(other));
        let free = free.map(|name| self.path(name));
        let rename = move || {
            if kind == 0 {
                shift(&media, &files);
                return;
            }
            // Another file gets the name of the one that leaves.
            if let Some(free) = free.filter(|_| kind == 1) {
                fs::create_dir_all(free.parent().unwrap()).unwrap();
                fs::rename(&one, free).unwrap();
                let _ = fs::rename(other, one);
                return;
            }
            let aside = one.with_extension("aside");
            fs::rename(&one, &aside).unwrap();
            // They may be the same file.
            let _ = fs::rename(&other, &one);
            fs::rename(aside, other).unwrap();
        };
        if is_listed {
            self.home.when_read("", rename);
            return;
        }
        let mut rename = Some(rename);
        self.home
            .when_looked_at(&format!("{looked_at}.mkv"), move || {
                rename.take().unwrap()();
                false
            });
    }

    /// With a `fuse` the process dies after that many steps, if there are so many.
    async fn scan(&mut self, fuse: Option<usize>) -> bool {
        let files = self.instances();
        self.started.extend(files.clone());
        let mut contents = HashSet::new();
        let shared = files.values().filter(|file| !contents.insert(file.0));
        self.shared.extend(shared.map(|file| file.0));
        let new = files.into_values().filter(|file| self.seen.insert(*file));
        self.new.extend(new.collect::<Vec<_>>());
        *self.home.store.fuse.lock().unwrap() = fuse;
        // As the job does.
        let mut summary = self.home.try_scan().await;
        while summary.as_ref().is_ok_and(|summary| summary.is_outdated) {
            self.note_rows();
            summary = self.home.try_scan().await;
        }
        let is_done = summary.is_ok();
        *self.home.store.fuse.lock().unwrap() = None;
        self.log.push(format!("scan {fuse:?}: {}", self.state()));
        is_done
    }

    /// After an interrupted scan nobody knows whether another version has already taken the
    /// place of a file that is gone. The file may come back before the next scan.
    fn note_replaced(&mut self) {
        self.note_rows();
        let files = self.instances();
        let rows = self.home.rows();
        for (name, file) in &files {
            let progress = self.home.movie(&format!("{name}.mkv")).progress;
            let owner = progress.and_then(|progress| self.known.owners.get(&progress));
            let place = progress.and_then(|progress| self.known.places.get(&progress));
            // One of several links may have been copied before it was removed.
            if owner.is_some_and(|owner| owner.0 == file.0) && place != Some(name) {
                self.known
                    .owners
                    .extend(progress.map(|progress| (progress, *file)));
                continue;
            }
            let is_gone = |owner: &Instance| files.values().all(|other| other != owner);
            if owner.is_some_and(|owner| owner.0 != file.0 && is_gone(owner)) {
                self.known.given_up.extend(progress);
            }
        }
        self.note_put_away();
        // Its row may have gone in favour of that of a link or copy.
        for progress in &self.known.put_away {
            let owner = self.known.owners[progress];
            let mut rows = rows
                .keys()
                .filter_map(|path| files.get(path.strip_suffix(".mkv")?));
            if rows.any(|file| file.0 == owner.0) {
                self.known.given_up.insert(*progress);
            }
        }
    }

    /// A scan that is not the last one may have added rows, too.
    fn note_rows(&mut self) {
        let rows = self.home.rows();
        let mut files = self.instances();
        files.retain(|name, _| rows.contains_key(&format!("{name}.mkv")));
        self.before.extend(files);
    }

    fn note_put_away(&mut self) {
        let rows = self.home.rows().into_keys();
        let shown = rows.filter_map(|path| self.home.movie(&path).progress);
        let mut hidden: HashSet<_> = self.known.owners.keys().copied().collect();
        for progress in shown {
            hidden.remove(&progress);
        }
        self.known.put_away = hidden;
    }

    /// Every row with its file, for messages.
    fn state(&self) -> String {
        let files = self.instances();
        let rows = self.home.rows().into_iter().map(|(path, id)| {
            let name = path.trim_end_matches(".mkv");
            let file = files
                .get(name)
                .map(|(size, inode)| (size - (2 << 20), inode));
            let progress = self.home.movie(&path).progress;
            format!("{name} #{id} {file:?} {progress:?}")
        });
        rows.collect::<Vec<_>>().join(", ")
    }

    /// Compares what the scan has made of the changes with the rule.
    fn check(&mut self) -> Result<(), String> {
        self.check_tags()?;
        let files = self.instances();
        let progress = |name: &&str| self.home.movie(&format!("{name}.mkv")).progress;
        let now: BTreeMap<&str, Option<u64>> =
            files.keys().map(|name| (*name, progress(name))).collect();
        let is_there = |file: &Instance| files.values().any(|other| other == file);
        // The file that was moved to another disk, unless there are several it could be.
        // After a restore the record is about later versions of the files.
        let copy = |owner: &Instance| {
            let is_same = |file: &&Instance| file.0 == owner.0;
            let gone = self.seen.iter().filter(is_same);
            let gone = gone.filter(|file| !is_there(file)).count();
            let mut same = files.values().filter(is_same);
            let copy = same.next().filter(|copy| self.new.contains(copy));
            let is_clear = !self.is_restored && !self.replaced.contains(&owner.0);
            let is_clear = is_clear && gone == 1 && same.next().is_none();
            copy.copied().filter(|_| is_clear)
        };
        let mut owners = self.known.owners.clone();
        let (mut shown, mut replaced) = (HashSet::new(), HashSet::new());
        for (name, progress) in &now {
            let Some(progress) = progress else { continue };
            if !shown.insert(progress) {
                return Err(format!(
                    "{name} is not the only one with the progress {progress}"
                ));
            }
            let Some(owner) = self.known.owners.get(progress) else {
                return Err(format!("{name} has the progress {progress} of nobody"));
            };
            let file = files[name];
            if owner.0 != file.0 {
                self.known.renewed.insert(*progress);
                replaced.insert(owner.0);
            }
            if self.known.given_up.remove(progress) {
                owners.insert(*progress, file);
                continue;
            }
            // Another version may take the place of a file, but not while that is there, and
            // nor may another movie.
            // Copies that had a row of their own do not count.
            let place = self.known.places.get(progress);
            let mut same = self.before.iter().filter(|(_, other)| other.0 == owner.0);
            let has_copy = same.any(|(name, _)| Some(name) != place);
            let is_gone = has_copy || !is_there(owner) && copy(owner).is_none();
            if owner.0 != file.0 && !(is_gone && self.may_replace(name, file)) {
                return Err(format!("{name} has the progress {progress} of {owner:?}"));
            }
            owners.insert(*progress, file);
        }
        for (progress, owner) in &self.known.owners {
            if now.values().any(|other| *other == Some(*progress)) {
                continue;
            }
            if self.known.given_up.contains(progress) {
                continue;
            }
            for (name, file) in &files {
                let is_same = file == owner || copy(owner) == Some(*file);
                let own = now[name].and_then(|own| owners.get(&own));
                let mut before = self.before.iter();
                let had_row = before.any(|(other, had)| other == name && had.0 == file.0);
                // Of several copies one without any tags is chosen first.
                let is_chosen = !self.shared.contains(&file.0)
                    || self.home.movie(&format!("{name}.mkv")).tags.is_empty();
                let is_optional = self.known.optional.contains(progress)
                    || had_row && self.known.put_away.contains(progress)
                    || !is_chosen;
                if is_same && !is_optional && own.is_none_or(|own| own.0 != file.0) {
                    return Err(format!("{name} lost the progress {progress}"));
                }
            }
            if files.values().any(|file| file.0 == owner.0) {
                self.known.given_up.insert(*progress);
            }
        }
        self.known.owners = owners;
        let shown = now
            .iter()
            .filter_map(|(name, progress)| Some(((*progress)?, *name)));
        self.known.places.extend(shown);
        self.before = files.clone().into_iter().collect();
        let rows = self.home.rows();
        for (name, file) in &files {
            let row = rows[&format!("{name}.mkv")];
            let last = self.last.insert((row, *name), file.0);
            replaced.extend(last.filter(|last| *last != file.0 && self.is_new(file.0)));
        }
        // Nothing is known about a file any more once another one has taken its place.
        self.seen.retain(|seen| !replaced.contains(&seen.0));
        self.names.retain(|content, _| !replaced.contains(content));
        self.replaced.extend(replaced);
        for (name, file) in &files {
            self.seen.insert(*file);
            let names = self.names.entry(file.0).or_default();
            names.insert(name.rsplit('/').next().unwrap());
        }
        self.new.clear();
        self.started.clear();
        self.note_put_away();
        self.is_restored = false;
        Ok(())
    }

    fn tags(&self, name: &str) -> BTreeSet<u64> {
        self.home.movie(&format!("{name}.mkv")).tags
    }

    /// Tags stay with the content as well. Another version of the movie may get them, too, but
    /// after an interrupted scan nobody knows that it has.
    fn check_new_tags(&mut self, is_done: bool) -> Result<(), String> {
        let files = self.instances();
        for (name, file) in &files {
            for tag in self.tags(name) {
                if !self.tagged.contains(&(tag, file.0)) && !self.may_replace(name, *file) {
                    return Err(format!("{name} has the tag {tag}"));
                }
                self.tagged.insert((tag, file.0));
                let owner = self.known.tags.entry(tag).or_insert(file.0);
                if files.values().all(|other| other.0 != *owner) {
                    *owner = file.0;
                    if !is_done {
                        self.known.tags.remove(&tag);
                    }
                }
            }
        }
        Ok(())
    }

    fn check_tags(&mut self) -> Result<(), String> {
        self.check_new_tags(true)?;
        let files = self.instances();
        for (tag, content) in &self.known.tags {
            let instances = self.seen.iter().filter(|seen| seen.0 == *content);
            let is_clear = !self.has_restored && instances.count() == 1;
            if !is_clear || self.shared.contains(content) {
                continue;
            }
            let mut same = files.iter().filter(|(_, file)| file.0 == *content);
            if let Some((name, _)) = same.find(|(name, _)| !self.tags(name).contains(tag)) {
                return Err(format!("{name} lost the tag {tag}"));
            }
        }
        Ok(())
    }

    /// Whether the file may be another version of the movie that had this name, or the one it
    /// had when the scan started.
    fn may_replace(&self, name: &str, file: Instance) -> bool {
        let mut names = self.started.iter().filter(|(_, other)| *other == file);
        self.is_version(name, file) || names.any(|(name, _)| self.is_version(name, file))
    }

    /// Whether the content was never seen before, or its movie had a name of the same one.
    /// Without a row for it no other name is allowed.
    fn is_version(&self, name: &str, file: Instance) -> bool {
        let is_same = |other: &str| name.rsplit('/').next() == other.rsplit('/').next();
        let mut before = self.before.iter().filter(|(_, other)| other.0 == file.0);
        let mut names = self.names.get(&file.0).into_iter().flatten();
        self.is_new(file.0)
            || before.any(|(other, _)| is_same(other))
            || names.all(|other| is_same(other))
    }

    fn is_new(&self, content: u64) -> bool {
        let mut seen = self.seen.iter().filter(|seen| seen.0 == content);
        seen.all(|seen| self.new.contains(seen))
    }

    fn restore(&mut self, is_core: bool) {
        let Some((backup, known, files)) = self.saved.clone() else {
            return;
        };
        self.home.store.restore(&self.home.media, backup, is_core);
        self.log
            .push(format!("restore, core {is_core}: {}", self.state()));
        let later = std::mem::replace(&mut self.known, known);
        let rows = self.home.rows().into_keys();
        let rows: HashSet<_> = rows
            .filter_map(|path| self.home.movie(&path).progress)
            .collect();
        // The archive says which file that was at first.
        let renewed = later.renewed.difference(&rows).copied();
        self.known.given_up.extend(renewed);
        for (progress, owner) in later.owners {
            // What the database does not have comes from the archive, which was not replaced.
            if is_core && !rows.contains(&progress) {
                let was_known = self.known.owners.insert(progress, owner).is_some();
                self.known.places.insert(progress, later.places[&progress]);
                if !was_known || later.given_up.contains(&progress) {
                    self.known.optional.insert(progress);
                }
            }
        }
        (self.is_restored, self.has_restored) = (true, true);
        // When a row had another file at the same path later, that is the one it is known by.
        let recorded = Record::new(&data_dir(&self.home.media), text(&self.home.media));
        let recorded = recorded.load().snapshot;
        for (path, id) in self.home.rows() {
            let full = self.home.media.join(&path);
            let Some(seen) = recorded.seen(id, text(&full)) else {
                continue;
            };
            let seen = (seen.file.size, seen.file.inode);
            if files.get(path.trim_end_matches(".mkv")) != Some(&seen) {
                self.known.given_up.extend(self.home.movie(&path).progress);
                let owners = self.known.owners.iter();
                let same = owners.filter(|(_, owner)| **owner == seen);
                self.known
                    .given_up
                    .extend(same.map(|(progress, _)| *progress));
            }
        }
    }

    async fn run(&mut self, has_deaths: bool) -> Result<(), String> {
        for _ in 0..12 {
            for _ in 0..=self.random.below(4) {
                self.change();
            }
            if has_deaths && self.random.below(3) == 0 {
                let fuse = self.random.below(10);
                if self.random.below(2) == 0 {
                    self.rename_during_scan();
                }
                self.scan(Some(fuse)).await;
                self.home.change_nothing();
                self.note_replaced();
                self.check_new_tags(false)?;
                if self.random.below(2) == 0 {
                    self.change();
                }
            }
            if self.random.below(4) == 0 {
                self.rename_during_scan();
            }
            if !self.scan(None).await {
                return Err("the scan failed".to_owned());
            }
            self.home.change_nothing();
            self.check()?;
            let before = self.home.store.backup(&self.home.media);
            self.scan(None).await;
            if before != self.home.store.backup(&self.home.media) {
                return Err("the second scan changed something".to_owned());
            }
            let files = self.files();
            if let Some(name) = self.random.pick(&files).copied() {
                self.watch(name);
                self.log.push(format!("watch {name}: {}", self.progress));
            }
            if self.random.below(3) == 0 {
                if let Some(name) = self.random.pick(&files).copied() {
                    self.tag(name);
                }
            }
            match self.random.below(8) {
                0 => {
                    self.log.push("save".to_owned());
                    let backup = self.home.store.backup(&self.home.media);
                    self.saved = Some((backup, self.known.clone(), self.instances()));
                }
                1 => self.restore(false),
                2 => self.restore(true),
                _ => {}
            }
        }
        Ok(())
    }
}

/// `a` gets the name of `b`, and so on.
fn shift(media: &Path, files: &[&str]) {
    let files = files.iter().filter(|name| !name.contains('/'));
    let files: Vec<_> = files
        .map(|name| media.join(format!("{name}.mkv")))
        .collect();
    for pair in files.windows(2).rev() {
        fs::rename(&pair[0], &pair[1]).unwrap();
    }
}

/// `SCAN_SEEDS=5000` tries more.
#[tokio::test]
async fn diff_111_progress_stays_with_its_file_whatever_happens() {
    let seeds = std::env::var("SCAN_SEEDS").map_or(60, |seeds| seeds.parse().unwrap());
    for seed in 1..=seeds {
        let mut world = World::new(seed).await;
        if let Err(error) = world.run(seed % 2 == 0).await {
            panic!("seed {seed}: {error}\n{}", world.log.join("\n"));
        }
    }
}
