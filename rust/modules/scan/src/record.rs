//! What the last scan of a library saw, one file per library.
//!
//! It tells renamed files (DIFF-111) and offline disks (DIFF-110) from deleted files. The
//! next scan rebuilds it when it is lost.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mt_fs::{read_capped, write_atomic, PathError, Root};
use mt_localmeta::{split_path, MediaFs, Stat};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const VERSION: u32 = 1;
/// Room for more than a million videos.
const MAX_SIZE: usize = 256 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Fingerprint {
    pub size: u64,
    pub mtime_ns: i64,
    /// Device and inode.
    pub id: (u64, u64),
    /// See [`MediaFs::file_system`].
    pub file_system: Option<u64>,
}

impl Fingerprint {
    pub(crate) fn of(stat: &Stat) -> Self {
        Self {
            size: stat.size,
            mtime_ns: nanoseconds(stat.modified),
            id: stat.id,
            file_system: None,
        }
    }

    /// What a rename does not change.
    pub(crate) fn content(&self) -> (u64, i64) {
        (self.size, self.mtime_ns)
    }
}

fn nanoseconds(time: SystemTime) -> i64 {
    let count = |duration: Duration| i64::try_from(duration.as_nanos()).unwrap_or(i64::MAX);
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => count(after),
        Err(before) => -count(before.duration()),
    }
}

pub(crate) type Files = BTreeMap<String, Fingerprint>;

/// `None` when `path` is missing.
pub(crate) fn is_mount(fs: &dyn MediaFs, path: &str) -> Option<bool> {
    let device = |path| fs.stat(path).ok().map(|stat| stat.id.0);
    let own = device(path)?;
    Some(device(split_path(path).0) != Some(own))
}

/// The closest folder above `path` that `is_wanted`.
pub(crate) fn folder_above(path: &str, is_wanted: impl Fn(&str) -> bool) -> Option<&str> {
    let mut path = path;
    loop {
        let (parent, _) = split_path(path);
        if parent.len() >= path.len() {
            return None;
        }
        if is_wanted(parent) {
            return Some(parent);
        }
        path = parent;
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Snapshot {
    /// Videos by path. A row whose file is missing keeps its entry.
    pub files: Files,
    /// The media root, if it is one, and those below it. One that is offline stays as long
    /// as it has rows.
    pub mounts: BTreeSet<String>,
    /// Set while a large part of the library is missing: the last id from before. Rows added
    /// since would make the missing part look small.
    pub last_id_before_loss: Option<i64>,
}

impl Snapshot {
    /// Adds the mounts of a walk, and to every file which file system it is on.
    pub(crate) fn note_mounts(&mut self, fs: &dyn MediaFs, root: &str, mounts: BTreeSet<String>) {
        self.mounts = mounts;
        let mut file_systems = HashMap::new();
        for (path, file) in &mut self.files {
            let volume = volume_of(&self.mounts, root, path);
            let known = file_systems.entry(volume.to_owned());
            file.file_system = *known.or_insert_with(|| fs.file_system(volume));
        }
    }
}

/// The mount `path` is on, or `root`.
pub(crate) fn volume_of<'a>(mounts: &BTreeSet<String>, root: &'a str, path: &'a str) -> &'a str {
    folder_above(path, |folder| mounts.contains(folder)).unwrap_or(root)
}

#[derive(Serialize, Deserialize)]
struct Content<L, S> {
    version: u32,
    library: L,
    snapshot: S,
}

/// Where the record of one library is kept.
#[derive(Debug, Clone)]
pub(crate) struct Record {
    data_dir: PathBuf,
    name: String,
    media_root: String,
}

impl Record {
    pub(crate) fn new(data_dir: &Path, media_root: &str) -> Self {
        let digest = Sha256::digest(media_root);
        let digest: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
        Self {
            data_dir: data_dir.to_path_buf(),
            name: format!("scan/{digest}.json"),
            media_root: media_root.to_owned(),
        }
    }

    /// Empty before the first scan, and when the record cannot be used.
    pub(crate) fn load(&self) -> Snapshot {
        self.read().unwrap_or_else(|error| {
            tracing::warn!(
                "上次扫描的文件记录读不了，这次认不出改名的文件: {}: {error}",
                self.media_root
            );
            Snapshot::default()
        })
    }

    fn read(&self) -> io::Result<Snapshot> {
        let root = Root::new(&self.data_dir).map_err(io::Error::other)?;
        let file = match root.resolve_existing(&self.name) {
            Err(PathError::NotFound) => return Ok(Snapshot::default()),
            file => file.map_err(io::Error::other)?,
        };
        let content: Content<String, Snapshot> =
            serde_json::from_slice(&read_capped(&file, MAX_SIZE)?)?;
        let is_usable = content.version == VERSION && content.library == self.media_root;
        Ok(if is_usable {
            content.snapshot
        } else {
            Snapshot::default()
        })
    }

    pub(crate) fn save(&self, snapshot: &Snapshot) {
        if let Err(error) = self.write(snapshot) {
            tracing::warn!(
                "没能保存这次扫描的文件记录，下次扫描可能认不出改名的文件: {}: {error}",
                self.media_root
            );
        }
    }

    fn write(&self, snapshot: &Snapshot) -> io::Result<()> {
        let content = Content {
            version: VERSION,
            library: &self.media_root,
            snapshot,
        };
        let root = Root::new(&self.data_dir).map_err(io::Error::other)?;
        let file = root.resolve_for_create(&self.name);
        let file = file.map_err(io::Error::other)?.create_parent()?;
        write_atomic(&file, &serde_json::to_vec(&content)?)
    }
}
