//! Random changes and killed processes: each movie that is there has its own progress (DIFF-111).

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use sdk::testkit::ModuleProcess;
use support::{write_large, Rig};

const ROUNDS: usize = 10;

struct Random(u64);

impl Random {
    /// xorshift64*
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as usize % limit
    }

    fn pick<T: Clone>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())].clone()
    }
}

struct World {
    rig: Rig,
    root: String,
    module: ModuleProcess,
    generation: u64,
    random: Random,
    /// The number of each file, which stands for its content.
    files: BTreeMap<String, u64>,
    /// Files outside of the library, and their old names.
    parked: BTreeMap<u64, String>,
    /// The files at the last scan. A new file that gets the name of one that is gone counts as
    /// a better version, so that must not happen here.
    seen: BTreeMap<String, u64>,
    /// The progress of these is as many seconds as their number.
    watched: BTreeSet<u64>,
    names: usize,
    log: Vec<String>,
}

impl World {
    async fn new(seed: u64) -> Self {
        let rig = Rig::new().await;
        let root = rig.library("anime").await;
        fs::create_dir(rig.world.dir().join("parked")).unwrap();
        let mut world = Self {
            module: rig.spawn(1).await,
            rig,
            root,
            generation: 1,
            random: Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1),
            files: BTreeMap::new(),
            parked: BTreeMap::new(),
            seen: BTreeMap::new(),
            watched: BTreeSet::new(),
            names: 0,
            log: Vec::new(),
        };
        for _ in 0..20 {
            world.add();
        }
        world.scan().await;
        world
    }

    fn path(&self, name: &str) -> PathBuf {
        self.rig.media.join("anime").join(name)
    }

    fn parked(&self, number: u64) -> PathBuf {
        self.rig.world.dir().join("parked").join(number.to_string())
    }

    fn new_name(&mut self) -> String {
        self.names += 1;
        let folder = self.random.pick(&["A", "B", "C"]);
        format!("{folder}/{}.mkv", self.names)
    }

    fn add(&mut self) {
        let (name, number) = (self.new_name(), self.names as u64);
        write_large(&self.path(&name), number);
        self.log.push(format!("new {name}"));
        self.files.insert(name, number);
    }

    fn rename(&mut self, from: &str, to: &str) {
        let target = self.path(to);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::rename(self.path(from), target).unwrap();
        let number = self.files.remove(from).unwrap();
        self.log.push(format!("{from} ({number}) -> {to}"));
        self.files.insert(to.to_owned(), number);
    }

    fn change(&mut self) {
        let names: Vec<_> = self.files.keys().cloned().collect();
        let numbers: BTreeSet<_> = self.seen.values().collect();
        let is_seen = |name: &&String| numbers.contains(&self.files[*name]);
        let seen: Vec<_> = names.iter().filter(is_seen).cloned().collect();
        let has_moved = |name: &&String| self.seen.get(*name) != self.files.get(*name);
        let settled: Vec<_> = seen
            .iter()
            .filter(|name| !has_moved(name))
            .cloned()
            .collect();
        match self.random.below(10) {
            0 if !names.is_empty() => {
                let (from, to) = (self.random.pick(&names), self.new_name());
                self.rename(&from, &to);
            }
            1 if !seen.is_empty() => {
                let (one, other) = (self.random.pick(&seen), self.random.pick(&seen));
                if one != other {
                    self.rename(&one, "aside");
                    self.rename(&other, &one);
                    self.rename("aside", &other);
                }
            }
            2 if !seen.is_empty() => {
                let start = self.random.below(seen.len());
                let mut to = self.new_name();
                for name in seen[start..].iter().take(6).rev() {
                    self.rename(name, &to);
                    to.clone_from(name);
                }
            }
            // To another disk.
            3 if !names.is_empty() => {
                let (from, to) = (self.random.pick(&names), self.new_name());
                let number = self.files.remove(&from).unwrap();
                write_large(&self.path(&to), number);
                fs::remove_file(self.path(&from)).unwrap();
                self.log.push(format!("{from} ({number}) copied to {to}"));
                self.files.insert(to, number);
            }
            4 | 5 if settled.len() > 8 => {
                let from = self.random.pick(&settled);
                let number = self.files.remove(&from).unwrap();
                fs::rename(self.path(&from), self.parked(number)).unwrap();
                self.log.push(format!("{from} ({number}) taken away"));
                self.parked.insert(number, from);
            }
            6 | 7 => self.bring_back(),
            // One that was there takes the name of one that is gone.
            8 if !seen.is_empty() => {
                let is_free = |name: &&String| !self.files.contains_key(*name);
                let free: Vec<_> = self.seen.keys().filter(is_free).cloned().collect();
                if !free.is_empty() {
                    let (from, to) = (self.random.pick(&seen), self.random.pick(&free));
                    self.rename(&from, &to);
                }
            }
            _ => self.add(),
        }
    }

    fn bring_back(&mut self) {
        let Some((number, old_name)) = self.parked.pop_first() else {
            return;
        };
        let is_free = !self.files.contains_key(&old_name);
        let keeps_name = is_free && self.random.below(3) > 0;
        let to = if keeps_name {
            old_name
        } else {
            self.new_name()
        };
        let (parked, target) = (self.parked(number), self.path(&to));
        let is_copy = self.random.below(2) == 0;
        if is_copy {
            fs::remove_file(parked).unwrap();
            write_large(&target, number);
        } else {
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::rename(parked, target).unwrap();
        }
        self.log
            .push(format!("{number} back as {to}, copied: {is_copy}"));
        self.files.insert(to, number);
    }

    async fn scan(&mut self) {
        let result = self.rig.scan(&self.module, &self.root).await;
        self.log.push(format!("scan: {result}"));
        self.seen.clone_from(&self.files);
    }

    /// Starts a scan, kills one of the two programs and waits until the scan is done.
    async fn interrupt(&mut self) {
        let request = format!("/api/scan?wait=0&media_root={}", self.root);
        self.module.get(&request).await;
        let wait = self.random.below(120) as u64;
        tokio::time::sleep(Duration::from_millis(wait)).await;
        if self.random.below(2) == 0 {
            self.log.push(format!("the module dies after {wait} ms"));
            self.module.kill();
            self.rig.world.host().interrupt_tasks();
            self.generation += 1;
            let host = self.rig.world.host();
            host.set_current_generation(self.generation);
            self.module = self.rig.spawn(self.generation).await;
        } else {
            self.log.push(format!("storaged dies after {wait} ms"));
            self.rig.kill_storaged();
            tokio::time::sleep(Duration::from_millis(30)).await;
            self.rig.start_storaged();
        }
        self.rig.settled_within(Duration::from_secs(60)).await;
        self.seen.clone_from(&self.files);
    }

    async fn watch_some(&mut self) {
        let prefix = self.rig.path("anime/");
        for movie in self.rig.movies() {
            let number = self.files[movie.path.strip_prefix(&prefix).unwrap()];
            if self.random.below(3) == 0 && self.watched.insert(number) {
                self.rig.watch(&movie, number as f64).await;
            }
        }
    }

    fn check(&self, seed: u64) {
        let prefix = self.rig.path("anime/");
        let rows = self.rig.movies().into_iter().map(|movie| {
            let name = movie.path.strip_prefix(&prefix).unwrap().to_owned();
            (
                name,
                movie.position.map(|position| position as u64 / 10_000_000),
            )
        });
        let rows: BTreeMap<_, _> = rows.collect();
        let expected = self.files.iter().map(|(name, number)| {
            let progress = self.watched.contains(number).then_some(*number);
            (name.clone(), progress)
        });
        let expected: BTreeMap<_, _> = expected.collect();
        let log = self.log.join("\n");
        assert_eq!(rows, expected, "seed {seed}:\n{log}");
    }
}

/// `SCAN_SEEDS=40` tries more.
#[tokio::test(flavor = "multi_thread")]
async fn diff_111_progress_stays_with_its_file_whatever_is_killed() {
    let seeds = std::env::var("SCAN_SEEDS").map_or(3, |seeds| seeds.parse().unwrap());
    for seed in 1..=seeds {
        let mut world = World::new(seed).await;
        for _ in 0..ROUNDS {
            world.watch_some().await;
            for _ in 0..=world.random.below(4) {
                world.change();
            }
            if world.random.below(2) == 0 {
                world.interrupt().await;
                if world.random.below(2) == 0 {
                    world.change();
                }
            }
            world.scan().await;
            world.check(seed);
        }
    }
}
