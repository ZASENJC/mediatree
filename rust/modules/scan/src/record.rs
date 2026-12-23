//! What the last scan of a library saw, one file per library.
//!
//! It tells renamed files (DIFF-111) and offline disks (DIFF-110) from deleted files.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mt_fs::{read_capped, write_atomic, PathError, Root};
use mt_localmeta::Stat;
use mt_store::removed::CLOCK_SET_MS;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use storage_api::args::Fingerprint;

const VERSION: u32 = 3;
/// Room for more than a million videos.
const MAX_SIZE: usize = 256 * 1024 * 1024;

pub(crate) fn fingerprint(stat: &Stat) -> Fingerprint {
    Fingerprint {
        size: stat.size,
        mtime_ns: nanoseconds(stat.modified),
        inode: stat.id.1,
    }
}

fn nanoseconds(time: SystemTime) -> i64 {
    let count = |duration: Duration| i64::try_from(duration.as_nanos()).unwrap_or(i64::MAX);
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => count(after),
        Err(before) => -count(before.duration()),
    }
}

/// Before this time, in seconds since 1970, the clock is wrong. See
/// [`mt_store::removed::CLOCK_SET_MS`].
pub(crate) const CLOCK_SET: i64 = (CLOCK_SET_MS / 1000) as i64;
/// How long the former places of files are kept, in seconds.
const MEMORY: i64 = 180 * 24 * 3600;

/// The file of a movie as a scan has found it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Seen {
    pub path: String,
    pub file: Fingerprint,
    /// See [`mt_localmeta::MediaFs::file_system`].
    pub file_system: Option<u64>,
    /// Since when the movie has been somewhere else, in seconds since 1970.
    pub until: Option<i64>,
}

/// A folder that has lost most of its files at once.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct Loss {
    pub folder: String,
    /// The newest movie from before. Those added since would make the loss look small.
    pub last_id: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Snapshot {
    /// By movie id, which stays the same when a file is renamed. A movie whose file is missing
    /// keeps its entry. Former places are there for databases that are restored from a
    /// backup, where the id may even be that of another movie.
    pub movies: BTreeMap<i64, Vec<Seen>>,
    /// The media root, if it is one, and those below it. One that is offline stays as long
    /// as it has movies.
    pub mounts: BTreeSet<String>,
    /// Since when the movies without a file are kept, by path and in seconds since 1970.
    pub missing_since: BTreeMap<String, i64>,
    pub losses: BTreeSet<Loss>,
}

impl Snapshot {
    /// The file a movie had at this path.
    pub(crate) fn seen(&self, id: i64, path: &str) -> Option<&Seen> {
        let mut seen = self.movies.get(&id)?.iter();
        seen.find(|seen| seen.path == path)
    }

    pub(crate) fn note(&mut self, id: i64, seen: Seen) {
        let places = self.movies.entry(id).or_default();
        places.retain(|place| place.path != seen.path);
        places.insert(0, seen);
    }

    /// Takes over what was `recorded` about files that `is_current` does not say to be at the
    /// path any more.
    pub(crate) fn remember(
        &mut self,
        recorded: &Self,
        now: i64,
        is_current: impl Fn(i64, &str) -> bool,
    ) {
        for (id, places) in &recorded.movies {
            for place in places {
                if self.seen(*id, &place.path).is_some() {
                    continue;
                }
                let since = place.until.filter(|since| *since >= CLOCK_SET);
                let since = since.map_or(now, |since| since.min(now));
                let until = (!is_current(*id, &place.path)).then_some(since);
                if until.is_none_or(|since| now - since < MEMORY) {
                    let place = Seen {
                        until,
                        ..place.clone()
                    };
                    self.movies.entry(*id).or_default().push(place);
                }
            }
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Content<L, S> {
    version: u32,
    library: L,
    snapshot: S,
}

/// Where the record of one library is kept, twice.
#[derive(Debug, Clone)]
pub(crate) struct Record {
    data_dir: PathBuf,
    names: [String; 2],
    media_root: String,
}

pub(crate) struct Loaded {
    pub snapshot: Snapshot,
    /// The record was there but could not be read.
    pub is_damaged: bool,
}

impl Record {
    pub(crate) fn new(data_dir: &Path, media_root: &str) -> Self {
        let digest = Sha256::digest(media_root);
        let digest: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
        Self {
            data_dir: data_dir.to_path_buf(),
            names: ["json", "backup.json"].map(|suffix| format!("scan/{digest}.{suffix}")),
            media_root: media_root.to_owned(),
        }
    }

    /// Empty before the first scan.
    pub(crate) fn load(&self) -> Loaded {
        let read = self.names.each_ref().map(|name| self.read(name));
        if let Err(error) = &read[0] {
            tracing::warn!("上次扫描的文件记录读不了: {}: {error}", self.media_root);
        }
        let is_damaged = !matches!(read, [Ok(Some(_)), _] | [Ok(None), Ok(None)]);
        let snapshot = read.into_iter().find_map(|read| read.ok().flatten());
        Loaded {
            snapshot: snapshot.unwrap_or_default(),
            is_damaged,
        }
    }

    fn read(&self, name: &str) -> io::Result<Option<Snapshot>> {
        let root = Root::new(&self.data_dir).map_err(io::Error::other)?;
        let file = match root.resolve_existing(name) {
            Err(PathError::NotFound) => return Ok(None),
            file => file.map_err(io::Error::other)?,
        };
        let content: Content<String, Snapshot> =
            serde_json::from_slice(&read_capped(&file, MAX_SIZE)?)?;
        if content.version != VERSION || content.library != self.media_root {
            return Err(io::Error::other("another version or another library"));
        }
        Ok(Some(content.snapshot))
    }

    pub(crate) fn save(&self, snapshot: &Snapshot) -> io::Result<()> {
        let content = Content {
            version: VERSION,
            library: &self.media_root,
            snapshot,
        };
        let content = serde_json::to_vec(&content)?;
        let root = Root::new(&self.data_dir).map_err(io::Error::other)?;
        for name in &self.names {
            let file = root.resolve_for_create(name);
            let file = file.map_err(io::Error::other)?.create_parent()?;
            write_atomic(&file, &content)?;
        }
        Ok(())
    }
}
