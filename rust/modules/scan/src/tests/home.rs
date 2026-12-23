use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use mt_localmeta::{DiskFs, Entry, MediaFs, Stat};
use serde_json::Value;

use super::run::{data_dir, library, Failed, Memory};
use super::text;
use crate::run::{scan_library, ScanSummary};

/// A library on the disk, with its rows in memory.
pub(super) struct Home {
    pub store: Memory,
    pub media: PathBuf,
    disks: Arc<Disks>,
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
        scan_library(&self.store, fs, library, data_dir).await
    }

    /// Makes a folder look like a mount of the file system `id`; 0 stands for one that does
    /// not say which it is, and 1 is the one everything else is on.
    pub fn mount(&self, name: &str, id: u64) {
        let mut disks = self.disks.mounts.lock().unwrap();
        disks.insert(text(&self.media.join(name)).to_owned(), id);
    }

    pub fn unmount(&self, name: &str) {
        let mut disks = self.disks.mounts.lock().unwrap();
        disks.remove(text(&self.media.join(name))).unwrap();
    }

    /// Runs `change` when the walk of the next scan reads a folder, which it has already
    /// listed before.
    pub fn when_read(&self, name: &str, change: impl FnOnce() + Send + 'static) {
        let folder = text(&self.media.join(name)).to_owned();
        *self.disks.change.lock().unwrap() = Some((folder, 1, Box::new(change)));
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

    /// Stores user data for a movie.
    pub fn watch(&self, name: &str) {
        self.store.used.lock().unwrap().insert(self.rows()[name]);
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

type Change = Box<dyn FnOnce() + Send>;

/// The real disk, except that some folders look like mounts.
#[derive(Default)]
struct Disks {
    /// The file systems by mount point.
    mounts: Mutex<BTreeMap<String, u64>>,
    is_silent: AtomicBool,
    /// What to do when a folder is read, and how many reads to let pass before.
    change: Mutex<Option<(String, usize, Change)>>,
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
        let mut stat = DiskFs.stat(path)?;
        if let Some((index, _)) = self.mount_of(path) {
            stat.id.0 = u64::MAX - index as u64;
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
        let mount = self.mount_of(path);
        mount.map_or(Some(1), |(_, id)| (id != 0).then_some(id))
    }

    fn mounts(&self, _: &str) -> Option<Vec<String>> {
        let mounts = self.mounts.lock().unwrap();
        let is_silent = self.is_silent.load(Ordering::Relaxed);
        (!is_silent).then(|| mounts.keys().cloned().collect())
    }
}
