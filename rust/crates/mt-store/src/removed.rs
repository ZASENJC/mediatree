//! Movies that scans removed, kept in `<data_dir>/removed` so that a file that comes back
//! gets its movie back (DIFF-121).
//!
//! There is a folder per library with a file per `scan.remove_movies`, named after the time.
//! Each line is one movie: 16 hex digits of the SHA-256 of the rest, a space, and a JSON
//! object. Only storaged writes here, and it replaces files whole.

use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use storage_api::args::Fingerprint;

use crate::queries::artwork::ArtworkReference;

/// The folder below the data directory.
pub const FOLDER: &str = "removed";

/// How long a removed movie is kept.
pub const MAX_AGE_MS: u64 = 180 * 24 * 3600 * 1000;

/// 2026-01-01 as Unix time in milliseconds. An earlier date comes from a clock that was not
/// set yet, as after a start without a battery, and says nothing about how long ago it was.
pub const CLOCK_SET_MS: u64 = 1_767_225_600_000;

/// A movie that can be restored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovedMovie {
    /// What `scan.restore_movies` calls it. One id may have been removed more than once.
    pub entry: String,
    /// The id it had.
    pub id: i64,
    /// Where its file was.
    pub path: String,
    /// What was known about the file.
    pub file: Option<Fingerprint>,
    /// Unix time in milliseconds.
    pub removed_at_ms: u64,
}

/// The movies removed by one command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Batch {
    /// `<removed_at_ms>-<number>`.
    pub name: String,
    /// Unix time in milliseconds.
    pub removed_at_ms: u64,
    /// Tells batches of the same millisecond apart.
    pub number: u32,
    /// The file.
    pub path: PathBuf,
}

impl Batch {
    /// The batch called `name` in `folder`; `None` for the name of anything else.
    #[must_use]
    pub fn named(folder: &Path, name: &str) -> Option<Self> {
        let (time, number) = name.split_once('-')?;
        let (removed_at_ms, number) = (time.parse().ok()?, number.parse().ok()?);
        // `+1-0` parses as well.
        let is_exact = name == format!("{removed_at_ms}-{number}");
        is_exact.then(|| Self {
            name: name.to_owned(),
            removed_at_ms,
            number,
            path: folder.join(format!("{name}.jsonl")),
        })
    }

    /// Whether its time is up.
    #[must_use]
    pub fn is_expired(&self, now_ms: u64) -> bool {
        self.removed_at_ms >= CLOCK_SET_MS && now_ms.saturating_sub(self.removed_at_ms) > MAX_AGE_MS
    }
}

/// Where the movies of one library are, below the data directory.
#[must_use]
pub fn library_folder(media_root: &str) -> String {
    format!("{FOLDER}/{}", digest(media_root.as_bytes()))
}

/// The batches in a folder, oldest first. A missing folder has none.
///
/// # Errors
///
/// Whatever reading the folder reports.
pub fn batches(folder: &Path) -> io::Result<Vec<Batch>> {
    let entries = match fs::read_dir(folder) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries?,
    };
    let mut found = Vec::new();
    for entry in entries {
        let name = entry?.file_name();
        let name = name.to_str().and_then(|name| name.strip_suffix(".jsonl"));
        found.extend(name.and_then(|name| Batch::named(folder, name)));
    }
    found.sort_by_key(|batch| (batch.removed_at_ms, batch.number));
    Ok(found)
}

/// One line with its checksum, as [`lines`] reads it.
#[must_use]
pub fn sealed(movie: &str) -> String {
    format!("{} {movie}\n", digest(movie.as_bytes()))
}

/// Every line, with its JSON unless the line is damaged.
pub fn lines(content: &[u8]) -> impl Iterator<Item = (&[u8], Option<&[u8]>)> {
    let lines = content.split_inclusive(|byte| *byte == b'\n');
    lines.map(|line| {
        let sealed = line.strip_suffix(b"\n").and_then(|line| {
            let (checksum, rest) = line.split_at_checked(16)?;
            let movie = rest.strip_prefix(b" ")?;
            (digest(movie).as_bytes() == checksum).then_some(movie)
        });
        (line, sealed)
    })
}

/// What a line says about its movie, without the rest of the row.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Head {
    /// What was known about the file.
    #[serde(default)]
    pub file: Option<Fingerprint>,
    /// Its row.
    pub movie: HeadMovie,
}

/// The columns that tell movies apart.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[allow(missing_docs)]
pub struct HeadMovie {
    pub id: i64,
    pub path: String,
    pub media_root: String,
}

/// The movies removed from one library, latest first. What is damaged or cannot be read is
/// left out, because a scan has to go on without it.
#[must_use]
pub fn list(data_dir: &Path, media_root: &str) -> Vec<RemovedMovie> {
    let folder = data_dir.join(library_folder(media_root));
    let now = now_ms();
    let mut movies = Vec::new();
    for batch in batches(&folder).unwrap_or_default().iter().rev() {
        if batch.is_expired(now) {
            continue;
        }
        let content = fs::read(&batch.path).unwrap_or_default();
        let heads = lines(&content).filter_map(|(_, movie)| serde_json::from_slice(movie?).ok());
        let own = heads.filter(|head: &Head| head.movie.media_root == media_root);
        movies.extend(own.map(|head| RemovedMovie {
            entry: format!("{}/{}", batch.name, head.movie.id),
            id: head.movie.id,
            path: head.movie.path,
            file: head.file,
            removed_at_ms: batch.removed_at_ms,
        }));
    }
    movies
}

/// Hands the pictures of every removed movie to `visit`. They have to outlive it, or it
/// comes back without the cover its user uploaded.
///
/// # Errors
///
/// Whatever reading a file reports; `visit` has then not seen everything.
pub fn artwork_references(
    data_dir: &Path,
    mut visit: impl FnMut(ArtworkReference<'_>),
) -> io::Result<()> {
    #[derive(Deserialize)]
    struct Pictures {
        movie: Map<String, Value>,
    }
    for folder in library_folders(data_dir)? {
        for batch in batches(&folder)? {
            let content = match fs::read(&batch.path) {
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                content => content?,
            };
            for movie in lines(&content).filter_map(|(_, movie)| movie) {
                let Pictures { movie } = serde_json::from_slice(movie)?;
                let text = |name: &str| {
                    let value = movie.get(name).and_then(Value::as_str);
                    value.filter(|value| !value.is_empty())
                };
                visit(ArtworkReference {
                    path: text("path").unwrap_or_default(),
                    cover_local: text("cover_local"),
                    cover_remote: text("cover_remote"),
                    fanart_local: text("fanart_local"),
                    episode_still: text("episode_still"),
                    episode_still_local: text("episode_still_local"),
                });
            }
        }
    }
    Ok(())
}

/// The folders of all libraries.
///
/// # Errors
///
/// Whatever reading the data directory reports; a missing folder is an empty one.
pub fn library_folders(data_dir: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(data_dir.join(FOLDER)) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries?,
    };
    let paths = entries.map(|entry| entry.map(|entry| entry.path()));
    let mut folders = paths.collect::<io::Result<Vec<_>>>()?;
    folders.retain(|path| path.is_dir());
    Ok(folders)
}

/// Unix time in milliseconds.
#[must_use]
pub fn now_ms() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    u64::try_from(now.unwrap_or_default().as_millis()).unwrap_or(u64::MAX)
}

fn digest(content: &[u8]) -> String {
    let digest = Sha256::digest(content);
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}
