use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use mt_localmeta::{DiskFs, Entry, MediaFs, Stat};
use serde_json::Value;

use super::run::{data_dir, library, Failed, Memory, Movie};
use super::text;
use crate::known::now;
use crate::run::{scan_library, ScanSummary};

/// A library on the disk, with its rows in memory.
pub(super) struct Home {
    pub store: Memory,
    pub media: PathBuf,
    disks: Arc<Disks>,
    /// What the clock says instead of the time, in seconds since 1970.
    pub clock: Mutex<Option<i64>>,
    _temporary: tempfile::TempDir,
}

impl Home {
    /// Every file has its own size.
    pub fn with(names: &[&str]) -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let home = Self {
            store: Memory::default(),
            media: temporary.path().join("media"),
            disks: Arc::default(),
            clock: Mutex::default(),
            _temporary: temporary,
        };
        for (index, name) in names.iter().enumerate() {
            home.write(name, index + 1, 0);
        }
        home
    }

    /// `age` in seconds decides the modification time.
    pub fn write(&self, name: &str, size: usize, age: u64) {
        let path = self.media.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, vec![b'x'; size]).unwrap();
        let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 - age);
        let file = File::options().write(true).open(path).unwrap();
        file.set_modified(modified).unwrap();
    }

    /// Writes a file that is large enough to be recognised as a copy. It takes no space, and
    /// `number` makes it one of its own.
    pub fn write_large(&self, name: &str, number: u64) {
        self.write(name, 0, 0);
        let file = File::options().write(true).open(self.media.join(name));
        let file = file.unwrap();
        let modified = file.metadata().unwrap().modified().unwrap();
        file.set_len((2 << 20) + number).unwrap();
        file.set_modified(modified).unwrap();
    }

    pub fn rename(&self, from: &str, to: &str) {
        let to = self.media.join(to);
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::rename(self.media.join(from), to).unwrap();
    }

    pub async fn scan(&self) -> ScanSummary {
        self.try_scan().await.unwrap()
    }

    pub async fn try_scan(&self) -> Result<ScanSummary, Failed> {
        let fs = Arc::clone(&self.disks);
        let (library, data_dir) = (library(&self.media), data_dir(&self.media));
        let now = self.clock.lock().unwrap().unwrap_or_else(now);
        scan_library(&self.store, fs, library, data_dir, now).await
    }

    /// The media folder itself has no name.
    fn folder(&self, name: &str) -> String {
        let folder = self.media.join(name);
        text(&folder).trim_end_matches('/').to_owned()
    }

    /// Makes a folder look like a mount of the file system `id`; 0 stands for one that does
    /// not say which it is, and 1 is the one everything else is on.
    pub fn mount(&self, name: &str, id: u64) {
        let mut disks = self.disks.mounts.lock().unwrap();
        disks.insert(self.folder(name), id);
    }

    pub fn unmount(&self, name: &str) {
        let mut disks = self.disks.mounts.lock().unwrap();
        disks.remove(&self.folder(name)).unwrap();
    }

    /// Has a folder replaced by another one with `files` when the walk of the next scan reads
    /// the folder `when`. It was a mount, and `next` is what is mounted there now.
    pub fn swap_when_read(
        &self,
        when: &str,
        name: &str,
        files: &'static [&str],
        next: Option<u64>,
    ) {
        let folder = PathBuf::from(self.folder(name));
        let parked = self.media.with_file_name("parked").join(name);
        fs::create_dir_all(parked.parent().unwrap()).unwrap();
        let disks = Arc::clone(&self.disks);
        self.when_read(when, move || {
            let mut mounts = disks.mounts.lock().unwrap();
            mounts.remove(text(&folder)).unwrap();
            mounts.extend(next.map(|id| (text(&folder).to_owned(), id)));
            fs::rename(&folder, parked).unwrap();
            fs::create_dir(&folder).unwrap();
            for file in files {
                fs::write(folder.join(file), file).unwrap();
            }
        });
    }

    pub fn mount_when_read(&self, name: &str, id: u64) {
        let folder = self.folder(name);
        let disks = Arc::clone(&self.disks);
        self.when_read(name, move || {
            disks.mounts.lock().unwrap().insert(folder, id);
        });
    }

    /// Runs `change` when the walk of the next scan reads a folder, which it has already
    /// listed before. All folders get an old time, or they would be listed twice.
    pub fn when_read(&self, name: &str, change: impl FnOnce() + Send + 'static) {
        age(&self.media);
        let folder = self.folder(name);
        *self.disks.change.lock().unwrap() = Some((folder, 1, Box::new(change)));
    }

    /// Runs `change` whenever a scan looks at the file, or at a folder and what is in it, until
    /// it returns `false`. The first time is before the folders are walked.
    pub fn when_looked_at(&self, name: &str, change: impl FnMut() -> bool + Send + 'static) {
        let file = self.folder(name);
        *self.disks.look.lock().unwrap() = Some((file, Box::new(change)));
    }

    /// Leaves out what [`Home::when_read`] and [`Home::when_looked_at`] had in mind, if it has
    /// not happened yet.
    pub fn change_nothing(&self) {
        *self.disks.change.lock().unwrap() = None;
        *self.disks.look.lock().unwrap() = None;
    }

    /// Has the file system number the files in some way.
    pub fn number_files(&self, numbers: Numbers) {
        *self.disks.numbers.lock().unwrap() = numbers;
    }

    pub fn rows(&self) -> BTreeMap<String, i64> {
        let rows = self.store.rows.lock().unwrap();
        let media = format!("{}/", text(&self.media));
        let rows = rows.iter();
        rows.map(|(path, id)| (path.strip_prefix(&media).unwrap().to_owned(), *id))
            .collect()
    }

    pub fn moves(&self) -> usize {
        self.store.moves.lock().unwrap().len()
    }

    /// The record of the last scan and its backup.
    pub fn records(&self) -> [PathBuf; 2] {
        let files = fs::read_dir(data_dir(&self.media).join("scan")).unwrap();
        let mut files: Vec<_> = files.map(|file| file.unwrap().path()).collect();
        files.sort_by_key(|file| text(file).ends_with(".backup.json"));
        files.try_into().unwrap()
    }

    /// Makes it look as if the missing files had been so for `days` more.
    pub fn wait(&self, days: i64) {
        let record = &self.records()[0];
        let mut content: Value = serde_json::from_slice(&fs::read(record).unwrap()).unwrap();
        let missing = content["snapshot"]["missing_since"].as_object_mut();
        for since in missing.unwrap().values_mut() {
            *since = (since.as_i64().unwrap() - days * 24 * 3600).into();
        }
        fs::write(record, content.to_string()).unwrap();
    }

    /// Stores progress for a movie, which is its id.
    pub fn watch(&self, name: &str) {
        let id = self.rows()[name];
        self.edit(name, |movie| movie.progress = Some(id as u64));
    }

    pub fn edit(&self, name: &str, edit: impl FnOnce(&mut Movie)) {
        let mut movies = self.store.movies.lock().unwrap();
        edit(movies.entry(self.rows()[name]).or_default());
    }

    pub fn movie(&self, name: &str) -> Movie {
        let movies = self.store.movies.lock().unwrap();
        let id = self.rows().get(name).copied();
        id.and_then(|id| movies.get(&id).cloned())
            .unwrap_or_default()
    }

    /// Moves a file or folder out of the library.
    pub fn park(&self, name: &str) {
        let parked = self.media.with_file_name("parked").join(name);
        fs::create_dir_all(parked.parent().unwrap()).unwrap();
        fs::rename(self.media.join(name), parked).unwrap();
    }

    /// Puts it back, instead of what is there now.
    pub fn unpark(&self, name: &str) {
        let place = self.media.join(name);
        let _ = fs::remove_dir_all(&place);
        fs::create_dir_all(place.parent().unwrap()).unwrap();
        fs::rename(self.media.with_file_name("parked").join(name), place).unwrap();
    }

    /// Has the system give no list of mounts, as outside of Linux.
    pub fn hide_mounts(&self) {
        self.disks.is_silent.store(true, Ordering::Relaxed);
    }
}

/// Gives the folder and those in it an old time.
pub(super) fn age(folder: &Path) {
    for entry in fs::read_dir(folder).unwrap().map(Result::unwrap) {
        if entry.file_type().unwrap().is_dir() {
            age(&entry.path());
        }
    }
    let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    File::open(folder).unwrap().set_modified(modified).unwrap();
}

/// Moves a file to another disk, or what looks like that: it gets another inode.
pub(super) fn copy(home: &Home, from: &str, to: &str) {
    let (from, to) = (home.media.join(from), home.media.join(to));
    let modified = fs::metadata(&from).unwrap().modified().unwrap();
    fs::create_dir_all(to.parent().unwrap()).unwrap();
    fs::copy(from, &to).unwrap();
    let file = fs::File::options().write(true).open(to).unwrap();
    file.set_modified(modified).unwrap();
}

type Change = Box<dyn FnOnce() + Send>;
type Look = Box<dyn FnMut() -> bool + Send>;

/// The inodes of a file system.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Numbers {
    #[default]
    Real,
    /// Another one every time.
    New,
    /// All files have the same.
    Same,
}

/// The real disk, except that some folders look like mounts.
#[derive(Default)]
struct Disks {
    /// The file systems by mount point.
    mounts: Mutex<BTreeMap<String, u64>>,
    is_silent: AtomicBool,
    /// What to do when a folder is read, and how many reads to let pass before.
    change: Mutex<Option<(String, usize, Change)>>,
    /// What to do when a file is looked at.
    look: Mutex<Option<(String, Look)>>,
    numbers: Mutex<Numbers>,
    looks: AtomicU64,
}

impl Disks {
    /// Later mount points sort behind the ones they are in.
    fn mount_of(&self, path: &str) -> Option<(usize, u64)> {
        let mounts = self.mounts.lock().unwrap();
        let on_it = |mount: &str| {
            let rest = path.strip_prefix(mount.trim_end_matches('/'));
            rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        };
        let mut mounts = mounts.iter().enumerate().rev();
        let (index, (_, id)) = mounts.find(|(_, (mount, _))| on_it(mount))?;
        Some((index, *id))
    }
}

impl MediaFs for Disks {
    fn read_dir(&self, dir: &str) -> io::Result<Vec<Entry>> {
        let mut change = self.change.lock().unwrap();
        if let Some((_, reads, _)) = change.as_mut().filter(|(folder, ..)| folder == dir) {
            if *reads > 0 {
                *reads -= 1;
            } else if let Some((_, _, change)) = change.take() {
                change();
            }
        }
        DiskFs.read_dir(dir)
    }

    fn stat(&self, path: &str) -> io::Result<Stat> {
        let mut look = self.look.lock().unwrap();
        let is_there = |at: &str| Path::new(path).starts_with(at);
        if let Some((_, change)) = look.as_mut().filter(|(at, _)| is_there(at)) {
            if !change() {
                *look = None;
            }
        }
        drop(look);
        let mut stat = DiskFs.stat(path)?;
        match *self.numbers.lock().unwrap() {
            Numbers::Real => {}
            Numbers::New => stat.id.1 = self.looks.fetch_add(1, Ordering::Relaxed),
            Numbers::Same => stat.id.1 = 7,
        }
        if let Some((index, id)) = self.mount_of(path).filter(|(_, id)| *id != 1) {
            stat.id.0 = id << 32 | index as u64;
        }
        Ok(stat)
    }

    fn read_file(&self, path: &str, limit: u64) -> io::Result<Vec<u8>> {
        DiskFs.read_file(path, limit)
    }

    fn is_link(&self, path: &str) -> bool {
        DiskFs.is_link(path)
    }

    fn file_system(&self, path: &str) -> Option<u64> {
        fs::metadata(path).ok()?;
        let mount = self.mount_of(path);
        mount.map_or(Some(1), |(_, id)| (id != 0).then_some(id))
    }

    fn mounts(&self, _: &str) -> Option<Vec<String>> {
        let mounts = self.mounts.lock().unwrap();
        let is_silent = self.is_silent.load(Ordering::Relaxed);
        (!is_silent).then(|| mounts.keys().cloned().collect())
    }
}
