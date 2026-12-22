//! The size and time of every video at its last scan, one file per library.
//!
//! Only used to recognise renamed files, and rebuilt by the next scan when it is lost.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mt_fs::{read_capped, write_atomic, PathError, Root};
use mt_localmeta::Stat;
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
}

impl Fingerprint {
    pub(crate) fn of(stat: &Stat) -> Self {
        Self {
            size: stat.size,
            mtime_ns: nanoseconds(stat.modified),
            id: stat.id,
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

/// Fingerprints by path.
pub(crate) type Files = BTreeMap<String, Fingerprint>;

#[derive(Serialize, Deserialize)]
struct Content<L, F> {
    version: u32,
    library: L,
    files: F,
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
    pub(crate) fn load(&self) -> Files {
        self.read().unwrap_or_else(|error| {
            tracing::warn!(
                "上次扫描的文件记录读不了，这次认不出改名的文件: {}: {error}",
                self.media_root
            );
            Files::new()
        })
    }

    fn read(&self) -> io::Result<Files> {
        let root = Root::new(&self.data_dir).map_err(io::Error::other)?;
        let file = match root.resolve_existing(&self.name) {
            Err(PathError::NotFound) => return Ok(Files::new()),
            file => file.map_err(io::Error::other)?,
        };
        let content: Content<String, Files> =
            serde_json::from_slice(&read_capped(&file, MAX_SIZE)?)?;
        let is_usable = content.version == VERSION && content.library == self.media_root;
        Ok(if is_usable {
            content.files
        } else {
            Files::new()
        })
    }

    pub(crate) fn save(&self, files: &Files) {
        if let Err(error) = self.write(files) {
            tracing::warn!(
                "没能保存这次扫描的文件记录，下次扫描可能认不出改名的文件: {}: {error}",
                self.media_root
            );
        }
    }

    fn write(&self, files: &Files) -> io::Result<()> {
        let content = Content {
            version: VERSION,
            library: &self.media_root,
            files,
        };
        let root = Root::new(&self.data_dir).map_err(io::Error::other)?;
        let file = root.resolve_for_create(&self.name);
        let file = file.map_err(io::Error::other)?.create_parent()?;
        write_atomic(&file, &serde_json::to_vec(&content)?)
    }
}
