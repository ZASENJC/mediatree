//! Random changes to a library: as long as the content of a file is there, so is its
//! progress, and no other file has it (DIFF-111).

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::os::unix::fs::MetadataExt;

use super::home::{copy, Home};
use super::run::{data_dir, Backup};
use super::text;
use crate::record::Record;

const NAMES: [&str; 7] = ["a", "b", "c", "x/a", "x/b", "y/a", "y/c"];

/// The length of a file, which is different for each content, and its inode.
type Instance = (u64, u64);

struct Random(u64);

impl Random {
    /// xorshift64*
    fn below(&mut self, limit: usize) -> usize {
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
    /// What is only in the archive: every file it could belong to has other progress.
    given_up: HashSet<u64>,
    /// All files that scans have seen.
    seen: HashSet<Instance>,
}

struct World {
    home: Home,
    random: Random,
    contents: u64,
    progress: u64,
    known: Known,
    saved: Option<(Backup, Known, BTreeMap<&'static str, Instance>)>,
    is_restored: bool,
    /// The files that the last scan was the first to see.
    new: HashSet<Instance>,
    parked: Vec<String>,
    log: Vec<String>,
}

impl World {
    async fn new(seed: u64) -> Self {
        let mut world = Self {
            home: Home::with(&[]),
            random: Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1),
            contents: 0,
            progress: 0,
            known: Known::default(),
            saved: None,
            is_restored: false,
            new: HashSet::new(),
            parked: Vec::new(),
            log: Vec::new(),
        };
        // Without any file the library would count as offline.
        for name in ["stays", "a", "b", "c", "x/a"] {
            world.write(name);
        }
        world.scan(None).await;
        world.check().unwrap();
        for name in ["a", "b", "c"] {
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
        let names = NAMES.into_iter();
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

    fn watch(&mut self, name: &str) {
        let instance = self.instance(name);
        self.progress += 1;
        self.home.edit(&format!("{name}.mkv"), |movie| {
            if let Some(old) = movie.progress.replace(self.progress) {
                self.known.given_up.insert(old);
            }
        });
        self.known.owners.insert(self.progress, instance);
    }

    /// Something a user does between two scans.
    fn change(&mut self) {
        let files = self.files();
        let (Some(from), Some(other)) = (self.random.pick(&files), self.random.pick(&files)) else {
            self.write("a");
            return;
        };
        let (from, other) = (*from, *other);
        let to = NAMES[self.random.below(NAMES.len())];
        let name = |name: &str| format!("{name}.mkv");
        let action = self.random.below(12);
        self.log.push(format!("{action} {from} {other} {to}"));
        match action {
            // Over another file as well.
            0..=2 => self.home.rename(&name(from), &name(to)),
            3 if from != other => {
                self.home.rename(&name(from), "swapping");
                self.home.rename(&name(other), &name(from));
                self.home.rename("swapping", &name(other));
            }
            4 => {
                let shifted: Vec<_> = ["a", "b", "c"]
                    .into_iter()
                    .filter(|name| files.contains(name))
                    .collect();
                for pair in shifted.windows(2).rev() {
                    self.home.rename(&name(pair[0]), &name(pair[1]));
                }
            }
            5 => self.write(to),
            6 | 7 if from != to => {
                let _ = fs::remove_file(self.path(to));
                copy(&self.home, &name(from), &name(to));
                if action == 7 {
                    fs::remove_file(self.path(from)).unwrap();
                }
            }
            8 => fs::remove_file(self.path(from)).unwrap(),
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

    /// Has two files swap their names when the next scan has already listed them.
    fn swap_during_scan(&mut self) {
        let files = self.files();
        let (Some(one), Some(other)) = (self.random.pick(&files), self.random.pick(&files)) else {
            return;
        };
        self.log.push(format!("swap {one} {other} during the scan"));
        let (one, other) = (self.path(one), self.path(other));
        self.home.when_read("", move || {
            let aside = one.with_extension("aside");
            fs::rename(&one, &aside).unwrap();
            // They may be the same file.
            let _ = fs::rename(&other, &one);
            fs::rename(aside, other).unwrap();
        });
    }

    /// With a `fuse` the process dies after that many steps, if there are so many.
    async fn scan(&mut self, fuse: Option<usize>) -> bool {
        self.new = self.instances().into_values().collect();
        self.new.retain(|file| self.known.seen.insert(*file));
        *self.home.store.fuse.lock().unwrap() = fuse;
        let is_done = self.home.try_scan().await.is_ok();
        *self.home.store.fuse.lock().unwrap() = None;
        self.log.push(format!("scan {fuse:?}: {}", self.state()));
        is_done
    }

    /// After an interrupted scan nobody knows whether another version has already taken the
    /// place of a file that is gone. The file may come back before the next scan.
    fn note_replaced(&mut self) {
        let files = self.instances();
        for (name, file) in &files {
            let progress = self.home.movie(&format!("{name}.mkv")).progress;
            let owner = progress.and_then(|progress| self.known.owners.get(&progress));
            let is_gone = |owner: &Instance| files.values().all(|other| other != owner);
            if owner.is_some_and(|owner| owner.0 != file.0 && is_gone(owner)) {
                self.known.given_up.extend(progress);
            }
        }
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
        let files = self.instances();
        let progress = |name: &&str| self.home.movie(&format!("{name}.mkv")).progress;
        let now: BTreeMap<&str, Option<u64>> =
            files.keys().map(|name| (*name, progress(name))).collect();
        let is_there = |file: &Instance| files.values().any(|other| other == file);
        // The file that was moved to another disk, unless there are several it could be.
        // After a restore the record is about later versions of the files.
        let copy = |owner: &Instance| {
            let is_same = |file: &&Instance| file.0 == owner.0;
            let gone = self.known.seen.iter().filter(is_same);
            let gone = gone.filter(|file| !is_there(file)).count();
            let mut same = files.values().filter(is_same);
            let copy = same.next().filter(|copy| self.new.contains(copy));
            let is_clear = !self.is_restored && gone == 1 && same.next().is_none();
            copy.copied().filter(|_| is_clear)
        };
        let mut owners = self.known.owners.clone();
        for (name, progress) in &now {
            let Some(progress) = progress else { continue };
            let Some(owner) = self.known.owners.get(progress) else {
                return Err(format!("{name} has the progress {progress} of nobody"));
            };
            let file = files[name];
            if self.known.given_up.remove(progress) {
                owners.insert(*progress, file);
                continue;
            }
            // Another version may take the place of a file, but not while that is there.
            if owner.0 != file.0 && (is_there(owner) || copy(owner).is_some()) {
                return Err(format!("{name} has the progress {progress} of {owner:?}"));
            }
            if owner.0 == file.0 || !is_there(owner) {
                owners.insert(*progress, file);
            }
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
                // The file has replaced one whose progress it got.
                let is_heir = now[name].is_some_and(|other| !is_there(&self.known.owners[&other]));
                if is_same && !is_heir {
                    return Err(format!("{name} lost the progress {progress}"));
                }
            }
            if files.values().any(|file| file.0 == owner.0) {
                self.known.given_up.insert(*progress);
            }
        }
        self.known.owners = owners;
        self.is_restored = false;
        Ok(())
    }

    fn restore(&mut self) {
        let Some((backup, known, files)) = self.saved.clone() else {
            return;
        };
        self.home.store.restore(&self.home.media, backup);
        self.log.push(format!("restore: {}", self.state()));
        self.known = known;
        self.is_restored = true;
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
                    self.swap_during_scan();
                }
                self.scan(Some(fuse)).await;
                self.home.change_nothing();
                self.note_replaced();
                if self.random.below(2) == 0 {
                    self.change();
                }
            }
            if !self.scan(None).await {
                return Err("the scan failed".to_owned());
            }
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
            match self.random.below(8) {
                0 => {
                    self.log.push("save".to_owned());
                    let backup = self.home.store.backup(&self.home.media);
                    self.saved = Some((backup, self.known.clone(), self.instances()));
                }
                1 => self.restore(),
                _ => {}
            }
        }
        Ok(())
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
