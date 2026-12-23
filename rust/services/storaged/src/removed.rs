//! The files of removed movies (DIFF-121). `mt_store::removed` describes the format.
//!
//! A movie is on disk before its row goes. What a crash can leave behind is a saved movie
//! whose row is still there; [`Archive::settle`] drops those before any other write can hide
//! them. Nothing is kept in memory, because a restored backup replaces the files along with
//! the database.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mt_fs::{write_atomic, PathError, Root};
use mt_store::removed::{
    batches, library_folder, library_folders, lines, now_ms, sealed, taken_back, Batch, Head,
    HeadMovie, TakenBack, FOLDER, TAKEN_BACK,
};
use rusqlite::{Connection, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value as Json};
use storage_api::args::Fingerprint;
use storage_api::{ErrorCode, StoragedError};

use crate::admin::sync_directory;
use crate::commands::removed::is_unchanged;
use crate::error::sqlite_error;
use crate::log;

const CHECK_EVERY: Duration = Duration::from_secs(24 * 3600);
const CHECK_AGAIN: Duration = Duration::from_secs(60);

/// One database row by column name.
pub type Columns = Map<String, Json>;

/// Everything that goes with a movie row. A `REAL` is `{"real": "7.5"}` and a `BLOB`
/// `{"blob": "00ff"}`, because JSON numbers do not keep them apart from the rest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedMovie {
    /// What the last scan saw of the file.
    pub file: Option<Fingerprint>,
    /// Whether the rest has progress, tags or categories.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_in_use: bool,
    /// Another movie got the progress, which is left out here.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_progress_given: bool,
    /// Its row.
    pub movie: Columns,
    /// Its rows, for every user.
    pub user_data: Vec<Columns>,
    /// Its rows.
    pub tags: Vec<Columns>,
    /// `id`, `name` and `created_at` of the categories it is in.
    pub categories: Vec<Columns>,
}

/// `<data_dir>/removed`. All writes happen under the service's gate.
#[derive(Debug)]
pub struct Archive {
    data_dir: PathBuf,
    max_bytes: u64,
    /// Files may hold movies that the database has: after a start, and after a failure.
    is_unsettled: bool,
    next_check: Instant,
}

impl Archive {
    pub(crate) fn new(data_dir: &Path, max_bytes: u64) -> Self {
        Self {
            data_dir: data_dir.to_owned(),
            max_bytes,
            is_unsettled: true,
            next_check: Instant::now(),
        }
    }

    /// Runs before every write. `uses_archive` is for the commands that must not go on when
    /// the files are in doubt.
    pub(crate) fn prepare(
        &mut self,
        conn: &Connection,
        uses_archive: bool,
    ) -> Result<(), StoragedError> {
        let is_due = Instant::now() >= self.next_check;
        if is_due || (uses_archive && self.is_unsettled) {
            let checked = self.settle(conn).and_then(|()| self.prune(conn));
            self.is_unsettled = checked.is_err();
            let wait = if checked.is_ok() {
                CHECK_EVERY
            } else {
                CHECK_AGAIN
            };
            self.next_check = Instant::now() + wait;
            if let Err(error) = checked {
                warn("the removed movies could not be checked", &error);
                if uses_archive {
                    return Err(error);
                }
            }
        }
        // Only the end of a command that got through says that the files are right.
        if uses_archive {
            self.doubt();
        }
        Ok(())
    }

    /// Makes the next write check the files.
    pub(crate) fn doubt(&mut self) {
        self.is_unsettled = true;
        self.next_check = Instant::now();
    }

    /// Runs after the transaction has committed. `removed` are the ids of the rows it has
    /// put into the archive with all they had. What that had about the same movies from earlier is outdated.
    pub(crate) fn finish(&mut self, conn: &Connection, removed: &[i64]) {
        let finished = taken_back(conn).map_err(sqlite_error).and_then(|movies| {
            let movies = movies.iter().flat_map(|(batch, movies)| {
                let outdated = movies.iter().filter(|(_, now)| removed.contains(now));
                outdated.map(move |(id, _)| format!("{batch}/{id}"))
            });
            self.drop_movies(&movies.collect::<Vec<_>>())
                .map_err(unusable)?;
            self.prune(conn)
        });
        match finished {
            Ok(()) => {
                self.is_unsettled = false;
                self.next_check = Instant::now() + CHECK_EVERY;
            }
            Err(error) => warn("old removed movies could not be deleted", &error),
        }
    }

    /// Saves movies about to be removed. They are on disk when this returns.
    pub(crate) fn save(
        &self,
        media_root: &str,
        movies: &[SavedMovie],
    ) -> Result<(), StoragedError> {
        let mut content = String::new();
        for movie in movies {
            let movie = serde_json::to_string(movie).map_err(StoragedError::io)?;
            content.push_str(&sealed(&movie));
        }
        self.write_batch(media_root, content.as_bytes())
            .map_err(|error| {
                failed(
                    "没有清理文件已不存在的影片，因为它们的记录存不进数据目录的 removed 文件夹",
                    &error,
                )
            })
    }

    fn write_batch(&self, media_root: &str, content: &[u8]) -> io::Result<()> {
        let library = library_folder(media_root);
        let folder = self.data_dir.join(&library);
        let now = now_ms();
        let unused = (0..).find_map(|number| {
            let batch = Batch::named(&folder, &format!("{now}-{number}"))?;
            (!batch.path.exists()).then_some(batch.name)
        });
        let name = unused.unwrap_or_default();
        self.write(&format!("{library}/{name}.jsonl"), content)?;
        // The folders may be new, and the file is lost with a folder that is.
        for path in [folder.as_path(), &self.data_dir.join(FOLDER)] {
            sync_directory(path).map_err(io::Error::other)?;
        }
        Ok(())
    }

    fn write(&self, relative: &str, content: &[u8]) -> io::Result<()> {
        let plain = |error| match error {
            PathError::Io(kind) => io::Error::from(kind),
            other => io::Error::other(other),
        };
        let root = Root::new(&self.data_dir).map_err(plain)?;
        let target = root.resolve_for_create(relative).map_err(plain)?;
        write_atomic(&target.create_parent()?, content)
    }

    /// The saved movies called `entries` in one library. What is damaged, gone or already
    /// back is left out.
    pub(crate) fn load<'a>(
        &self,
        conn: &Connection,
        media_root: &str,
        entries: impl Iterator<Item = &'a str>,
    ) -> Result<HashMap<String, SavedMovie>, StoragedError> {
        let taken_back = taken_back(conn).map_err(sqlite_error)?;
        let library = library_folder(media_root);
        let folder = self.data_dir.join(&library);
        let mut wanted: BTreeMap<&str, HashSet<i64>> = BTreeMap::new();
        for (batch, id) in entries.filter_map(split_entry) {
            if !is_back(&taken_back, &format!("{library}/{batch}"), id) {
                wanted.entry(batch).or_default().insert(id);
            }
        }
        let mut found = HashMap::new();
        for (name, ids) in wanted {
            let Some(batch) = Batch::named(&folder, name) else {
                continue;
            };
            let content = fs::read(&batch.path).unwrap_or_default();
            for movie in lines(&content).filter_map(|(_, movie)| movie) {
                let Some(head) = head(movie) else { continue };
                if ids.contains(&head.movie.id) && head.movie.media_root == media_root {
                    let saved = serde_json::from_slice(movie).ok();
                    let entry = format!("{name}/{}", head.movie.id);
                    found.extend(saved.map(|saved| (entry, saved)));
                }
            }
        }
        Ok(found)
    }

    /// Records in the same transaction which movies have come back: their [`Archive::key`] and
    /// the id they have now.
    pub(crate) fn note_restored(
        &self,
        tx: &Transaction<'_>,
        restored: &[(String, i64)],
    ) -> Result<(), StoragedError> {
        let mut noted = taken_back(tx).map_err(sqlite_error)?;
        noted.retain(|batch, _| self.data_dir.join(format!("{batch}.jsonl")).exists());
        for (key, now) in restored {
            if let Some((batch, id)) = split_entry(key) {
                noted.entry(batch.to_owned()).or_default().insert(id, *now);
            }
        }
        tx.execute(
            "INSERT INTO config (key, value) VALUES (?, ?) \
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [TAKEN_BACK, &json!(noted).to_string()],
        )
        .map(drop)
        .map_err(sqlite_error)
    }

    /// The name of an entry across libraries.
    pub(crate) fn key(media_root: &str, entry: &str) -> String {
        format!("{}/{entry}", library_folder(media_root))
    }

    /// Drops the movies of a removal that was not committed. One that differs from its row
    /// stays, because the database may be an older backup, and so does one that came back.
    fn settle(&self, conn: &Connection) -> Result<(), StoragedError> {
        let folders = library_folders(&self.data_dir).map_err(unusable)?;
        if folders.is_empty() {
            return Ok(());
        }
        let taken_back = taken_back(conn).map_err(sqlite_error)?;
        let mut settled = Vec::new();
        let mut damaged = 0;
        for folder in folders {
            remove_unfinished(&folder).map_err(unusable)?;
            let library = folder.file_name().unwrap_or_default().to_string_lossy();
            let library = format!("{FOLDER}/{library}");
            for batch in batches(&folder).map_err(unusable)? {
                let key = format!("{library}/{}", batch.name);
                let content = fs::read(&batch.path).unwrap_or_else(|error| {
                    warn("a file of removed movies cannot be read", &error);
                    Vec::new()
                });
                for (_, movie) in lines(&content) {
                    match movie.and_then(|movie| Some((movie, head(movie)?.movie))) {
                        None => damaged += 1,
                        Some((_, row)) if is_back(&taken_back, &key, row.id) => {}
                        Some((movie, row)) if is_present(conn, &row, movie)? => {
                            settled.push(format!("{key}/{}", row.id));
                        }
                        Some(_) => {}
                    }
                }
            }
        }
        if damaged > 0 {
            let fields = [("movies", json!(damaged))];
            log::warn("damaged removed movies are ignored", &fields);
        }
        self.drop_movies(&settled).map_err(unusable)
    }

    fn drop_movies(&self, keys: &[String]) -> io::Result<()> {
        let mut dropped: BTreeMap<&str, HashSet<i64>> = BTreeMap::new();
        for (batch, id) in keys.iter().filter_map(|key| split_entry(key)) {
            dropped.entry(batch).or_default().insert(id);
        }
        for (batch, ids) in dropped {
            let relative = format!("{batch}.jsonl");
            let path = self.data_dir.join(&relative);
            let content = match fs::read(&path) {
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                content => content?,
            };
            let (mut kept, mut has_movies) = (Vec::new(), false);
            for (line, movie) in lines(&content) {
                let movie = movie.and_then(head);
                if movie
                    .as_ref()
                    .is_some_and(|head| ids.contains(&head.movie.id))
                {
                    continue;
                }
                has_movies |= movie.is_some();
                kept.extend_from_slice(line);
            }
            if !has_movies {
                remove_batch(&path)?;
            } else if kept.len() < content.len() {
                self.write(&relative, &kept)?;
            }
        }
        Ok(())
    }

    fn prune(&self, conn: &Connection) -> Result<(), StoragedError> {
        let taken_back = taken_back(conn).map_err(sqlite_error)?;
        self.delete_oldest(&taken_back).map_err(unusable)
    }

    /// Deletes what is too old, then the oldest until the rest is small enough. Files whose
    /// movies are all back go first.
    fn delete_oldest(&self, taken_back: &TakenBack) -> io::Result<()> {
        let mut kept = Vec::new();
        let now = now_ms();
        for folder in library_folders(&self.data_dir)? {
            let library = folder.file_name().unwrap_or_default().to_string_lossy();
            for batch in batches(&folder)? {
                let size = fs::metadata(&batch.path)?.len();
                if batch.is_expired(now) {
                    remove_batch(&batch.path)?;
                    log::info("removed movies have expired", &describe(&batch, size));
                } else {
                    let back = taken_back.get(&format!("{FOLDER}/{library}/{}", batch.name));
                    let is_spent = match back {
                        Some(ids) => lines(&fs::read(&batch.path)?).count() <= ids.len(),
                        None => false,
                    };
                    kept.push((batch, size, is_spent));
                }
            }
        }
        let order = |batch: &Batch| (batch.removed_at_ms, batch.number);
        kept.sort_by_key(|(batch, _, is_spent)| (!is_spent, order(batch)));
        let mut total: u64 = kept.iter().map(|(_, size, _)| size).sum();
        // The latest batch stays whatever its size: its movies have only just been removed.
        for (batch, size, _) in kept.iter().rev().skip(1).rev() {
            if total <= self.max_bytes {
                break;
            }
            remove_batch(&batch.path)?;
            total -= size;
            log::warn(
                "removed movies take too much space, the oldest are deleted",
                &describe(batch, *size),
            );
        }
        Ok(())
    }
}

fn describe(batch: &Batch, size: u64) -> [(&'static str, Json); 3] {
    [
        ("file", json!(batch.path)),
        ("bytes", json!(size)),
        ("removed_at_ms", json!(batch.removed_at_ms)),
    ]
}

fn warn(message: &str, error: &dyn std::fmt::Display) {
    log::warn(message, &[("error", json!(error.to_string()))]);
}

fn split_entry(entry: &str) -> Option<(&str, i64)> {
    let (batch, id) = entry.rsplit_once('/')?;
    Some((batch, id.parse().ok()?))
}

fn is_back(taken_back: &TakenBack, batch: &str, id: i64) -> bool {
    taken_back
        .get(batch)
        .is_some_and(|ids| ids.contains_key(&id))
}

fn is_present(conn: &Connection, row: &HeadMovie, movie: &[u8]) -> Result<bool, StoragedError> {
    let has_row: bool = conn
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM movies WHERE id=? AND path=?)")
        .and_then(|mut statement| {
            statement.query_row(rusqlite::params![row.id, row.path], |row| row.get(0))
        })
        .map_err(sqlite_error)?;
    match serde_json::from_slice(movie) {
        Ok(saved) if has_row => is_unchanged(conn, &saved),
        _ => Ok(false),
    }
}

fn head(movie: &[u8]) -> Option<Head> {
    serde_json::from_slice(movie).ok()
}

fn remove_batch(path: &Path) -> io::Result<()> {
    fs::remove_file(path)?;
    sync_directory(path).map_err(io::Error::other)
}

/// Removes the temporary files of a process that was killed while it wrote.
fn remove_unfinished(folder: &Path) -> io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(".mt-") && name.ends_with(".tmp") {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

fn unusable(error: io::Error) -> StoragedError {
    failed(
        "没有处理文件已不存在的影片，因为数据目录的 removed 文件夹不能用",
        &error,
    )
}

fn failed(what: &str, error: &io::Error) -> StoragedError {
    let reason = match error.kind() {
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded => "磁盘空间不足".to_owned(),
        ErrorKind::ReadOnlyFilesystem => "数据目录是只读的".to_owned(),
        ErrorKind::PermissionDenied => "没有写入权限".to_owned(),
        _ => error.to_string(),
    };
    StoragedError::new(ErrorCode::ArchiveFailed, format!("{what}：{reason}"))
}
