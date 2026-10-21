//! Data-directory bootstrap.
//!
//! A6's `prepare_data_dir()` builds the state its recording starts from, and the
//! harness has to reproduce it *exactly*, because the corpus assumes it:
//!
//! * `browser.db` is a copy of `fixtures/db/user-state.db`, and
//!   `backups/corpus-restore.db` is a second copy (the `POST /api/restore` input);
//! * `covers/4bcf61ea241051a2.jpg` exists so `GET /api/cached-cover/*` has a 200;
//! * `stills/continue/<key>.jpg` exists, where `<key>` is
//!   `md5("continue:" + path + ":" + mtime_ns + ":" + size)[:16]` — the same
//!   algorithm `covers.continue_snapshot_path()` uses. A6 pre-seeds it because the
//!   fixture video is 2 seconds long and ffmpeg cannot extract a frame at 600s;
//! * `fonts/SourceHanSansCN-Bold.ttf` and `fonts/CorpusDeleteMe.ttf` exist (the
//!   delete case needs the second one);
//! * `releases/1.1.00/{app/main.py,frontend/dist/index.html,VERSION}` plus
//!   `releases/previous` make the `updater.rollback` success branch reachable;
//! * `config.json` has **no** admin credentials: the corpus's first write is
//!   `POST /api/auth/setup`.
//!
//! Copying A6's function rather than calling it keeps the harness language-pure
//! and makes the dependency explicit; `tools/golden/http_corpus.py` stays the
//! source of truth if it ever changes, and the mismatch would show up immediately
//! as a replay failure (the corpus is order-dependent, so a wrong precondition
//! fails loudly at the first dependent case).

use std::path::{Path, PathBuf};

use md5::Digest as _;

/// The fixture video whose mtime/size seed the continue-cover filename.
pub const CONTINUE_SOURCE: &str = "fixtures/media/Anime/Movie [tmdbid=603]/Movie [tmdbid=603].mkv";
/// A6's cached-cover key for the tiny JPEG.
pub const COVER_KEY: &str = "4bcf61ea241051a2";

pub struct Bootstrap {
    /// A6's tiny JPEG (642 bytes), taken from `fixtures/http-corpus/assets/cover.jpg`.
    ///
    /// It must be the *same bytes* the corpus uploads in its multipart cover cases:
    /// `POST /api/movies/20/cover` hashes the payload into `cover_local`, and the
    /// pre-seeded `covers/<key>.jpg` has to match that hash for the cached-cover
    /// case to return 200. Reading the committed asset instead of embedding a
    /// second copy makes the two impossible to drift apart.
    pub tiny_jpeg: Vec<u8>,
}

impl Bootstrap {
    /// The data directory a side must be started with.
    ///
    /// `prepare_data_dir` resolves the path first (A6's comment: macOS `/var` is a
    /// symlink to `/private/var`, and `/api/restore` compares `Path.resolve()`
    /// results). The harness must resolve too, otherwise `--left-data-dir
    /// /tmp/run/data-a` would replace `${DATA_DIR}` with a string the server then
    /// refuses as "outside data directory" — the file exists, but the two spellings
    /// of the same directory do not compare equal.
    pub fn resolved_data_dir(path: &Path) -> Result<PathBuf, String> {
        absolute(path)
    }

    /// Build a data directory equivalent to A6's `prepare_data_dir()`.
    pub fn prepare(
        &self,
        repo_root: &Path,
        data_dir: &Path,
        golden_db: &Path,
    ) -> Result<Vec<String>, String> {
        let data_dir = absolute(data_dir)?;
        let mut notes = Vec::new();
        if data_dir.exists() {
            std::fs::remove_dir_all(&data_dir)
                .map_err(|error| format!("cannot clear {}: {error}", data_dir.display()))?;
        }
        for sub in [
            "logs", "covers", "stills", "backups", "fonts", "releases", "updates",
        ] {
            std::fs::create_dir_all(data_dir.join(sub)).map_err(|error| {
                format!("cannot create {}: {error}", data_dir.join(sub).display())
            })?;
        }
        std::fs::copy(golden_db, data_dir.join("browser.db")).map_err(|error| {
            format!(
                "cannot copy {} to {}: {error}",
                golden_db.display(),
                data_dir.join("browser.db").display()
            )
        })?;
        std::fs::copy(golden_db, data_dir.join("backups/corpus-restore.db"))
            .map_err(|error| format!("cannot seed backups/corpus-restore.db: {error}"))?;
        notes.push(format!("browser.db <- {}", golden_db.display()));

        let jpeg = &self.tiny_jpeg;
        std::fs::write(
            data_dir.join("covers").join(format!("{COVER_KEY}.jpg")),
            jpeg,
        )
        .map_err(|error| format!("cannot seed covers/{COVER_KEY}.jpg: {error}"))?;

        // Continue-cover snapshot: A6 recomputes the key from the video's mtime and
        // size. If the fixture is missing, skip it: `GET /api/continue-cover/1`
        // then returns 404 on both sides, which still compares equal.
        let video = repo_root.join(CONTINUE_SOURCE);
        match std::fs::metadata(&video) {
            Ok(metadata) => {
                let key = continue_key(&video, &metadata)?;
                let snapshot = data_dir.join("stills/continue").join(format!("{key}.jpg"));
                if let Some(parent) = snapshot.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
                }
                std::fs::write(&snapshot, jpeg)
                    .map_err(|error| format!("cannot seed {}: {error}", snapshot.display()))?;
                notes.push(format!("stills/continue/{key}.jpg <- {CONTINUE_SOURCE}"));
            }
            Err(error) => notes.push(format!(
                "continue-cover snapshot skipped ({} unreadable: {error}); /api/continue-cover/1 will be 404 on both sides",
                video.display()
            )),
        }

        // A restorable, structurally valid but empty database (A6: "not random
        // bytes, that would be a corrupt-input symptom").
        self.seed_empty_database(golden_db, &data_dir.join("backups/corpus-upload.db"))?;

        std::fs::write(
            data_dir.join("fonts/SourceHanSansCN-Bold.ttf"),
            repeat_pattern(true, 3),
        )
        .map_err(|error| format!("cannot seed the default font: {error}"))?;
        std::fs::write(
            data_dir.join("fonts/CorpusDeleteMe.ttf"),
            repeat_pattern(false, 3),
        )
        .map_err(|error| format!("cannot seed the deletable font: {error}"))?;

        let previous = data_dir.join("releases/1.1.00");
        std::fs::create_dir_all(previous.join("app")).map_err(|error| {
            format!("cannot create {}: {error}", previous.join("app").display())
        })?;
        std::fs::create_dir_all(previous.join("frontend/dist")).map_err(|error| {
            format!(
                "cannot create {}: {error}",
                previous.join("frontend/dist").display()
            )
        })?;
        std::fs::write(
            previous.join("app/main.py"),
            "# contract-harness placeholder\n",
        )
        .map_err(|error| format!("cannot seed releases/1.1.00/app/main.py: {error}"))?;
        std::fs::write(
            previous.join("frontend/dist/index.html"),
            "<!doctype html><title>placeholder</title>\n",
        )
        .map_err(|error| {
            format!("cannot seed releases/1.1.00/frontend/dist/index.html: {error}")
        })?;
        std::fs::write(previous.join("VERSION"), "1.1.00\n")
            .map_err(|error| format!("cannot seed releases/1.1.00/VERSION: {error}"))?;
        std::fs::write(data_dir.join("releases/previous"), "1.1.00\n")
            .map_err(|error| format!("cannot seed releases/previous: {error}"))?;

        // No `auth_user` / `auth_password_hash`: the corpus registers the admin
        // itself with `POST /api/auth/setup`.
        let config = serde_json::json!({
            "javdb_base_url": "https://www.javdatabase.com",
            "tmdb_access_token": "replay-corpus-token-0123456789abcdef",
            "scrape_concurrency_per_library": 8,
            "scrape_global_concurrency": 16,
            "scraper_api_concurrency": 8,
            "scraper_http_timeout": 10.0,
            "update_check_enabled": true,
            "update_check_interval_hours": 24,
        });
        let text =
            serde_json::to_string_pretty(&config).map_err(|error| format!("config: {error}"))?;
        std::fs::write(data_dir.join("config.json"), format!("{text}\n"))
            .map_err(|error| format!("cannot write config.json: {error}"))?;

        Ok(notes)
    }

    /// Copy `browser.db` and delete every row, then VACUUM: a valid database with
    /// no data. `POST /api/restore/upload` restores it successfully, and the
    /// following `corrupts-database` case is the one that demonstrates F-06.
    fn seed_empty_database(&self, golden_db: &Path, target: &Path) -> Result<(), String> {
        std::fs::copy(golden_db, target).map_err(|error| {
            format!("cannot copy the golden db to {}: {error}", target.display())
        })?;
        let connection = rusqlite::Connection::open(target)
            .map_err(|error| format!("cannot open {}: {error}", target.display()))?;
        let mut statement = connection
            .prepare(
                "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
            )
            .map_err(|error| format!("cannot list tables: {error}"))?;
        let tables: Vec<String> = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|error| format!("cannot list tables: {error}"))?
            .filter_map(Result::ok)
            .collect();
        drop(statement);
        for table in &tables {
            connection
                .execute(
                    &format!("DELETE FROM \"{}\"", table.replace('"', "\"\"")),
                    [],
                )
                .map_err(|error| format!("cannot clear {table}: {error}"))?;
        }
        connection
            .execute_batch("VACUUM")
            .map_err(|error| format!("cannot vacuum {}: {error}", target.display()))?;
        Ok(())
    }
}

/// `md5("continue:" + resolved_path + ":" + mtime_ns + ":" + size)[:16]`.
///
/// `mtime_ns` is what Python's `st_mtime_ns` returns: nanoseconds since the epoch,
/// as an unsigned integer. The path is the *resolved* one (macOS `/var` is a
/// symlink to `/private/var`, and A6 normalizes for exactly that reason).
pub fn continue_key(video: &Path, metadata: &std::fs::Metadata) -> Result<String, String> {
    use std::time::UNIX_EPOCH;
    let mtime = metadata
        .modified()
        .map_err(|error| format!("cannot read mtime of {}: {error}", video.display()))?;
    let nanos = mtime
        .duration_since(UNIX_EPOCH)
        .map_err(|error| format!("mtime of {} is before the epoch: {error}", video.display()))?
        .as_nanos();
    let resolved = video
        .canonicalize()
        .map_err(|error| format!("cannot resolve {}: {error}", video.display()))?;
    let identity = format!("continue:{}:{nanos}:{}", resolved.display(), metadata.len());
    let digest = md5::Md5::digest(identity.as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(hex[..16].to_string())
}

/// `bytes(range(256)) * 3` (ascending) or `bytes(reversed(range(256))) * 3`
/// (descending): the two fake "font" fixtures A6 wrote into `fonts/`. They are not
/// real fonts; only their size, name and extension matter.
fn repeat_pattern(ascending: bool, count: u32) -> Vec<u8> {
    (0..count)
        .flat_map(|_| {
            (0..256u32).map(move |offset| {
                if ascending {
                    offset as u8
                } else {
                    (255 - offset) as u8
                }
            })
        })
        .collect()
}

fn absolute(path: &Path) -> Result<PathBuf, String> {
    if path.is_absolute() {
        // Resolve symlinks like Python's `Path.resolve()`: `/api/restore` compares
        // the resolved path against the resolved data root.
        let mut current = path.to_path_buf();
        // `canonicalize` fails on a path that does not exist yet; that is fine,
        // callers create it right after. Canonicalize the closest existing parent.
        if let Ok(resolved) = current.canonicalize() {
            return Ok(resolved);
        }
        let mut suffix: Vec<String> = Vec::new();
        while !current.exists() {
            let Some(name) = current
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
            else {
                break;
            };
            suffix.push(name);
            let Some(parent) = current.parent().map(Path::to_path_buf) else {
                break;
            };
            current = parent;
        }
        let mut resolved = current
            .canonicalize()
            .map_err(|error| format!("cannot resolve {}: {error}", current.display()))?;
        for name in suffix.iter().rev() {
            resolved.push(name);
        }
        Ok(resolved)
    } else {
        let cwd = std::env::current_dir()
            .map_err(|error| format!("cannot read the working directory: {error}"))?;
        absolute(&cwd.join(path))
    }
}

/// sha256 of a file's bytes, for the manifest block in the report.
pub fn sha256_file(path: &Path) -> Result<String, String> {
    let bytes =
        std::fs::read(path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let digest = sha2::Sha256::digest(&bytes);
    Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_patterns_match_pythons_bytes_times_n() {
        let forward = repeat_pattern(true, 3);
        let backward = repeat_pattern(false, 3);
        assert_eq!(forward.len(), 768);
        assert_eq!(backward.len(), 768);
        assert_eq!(forward[..3], [0, 1, 2]);
        assert_eq!(forward[767], 255);
        assert_eq!(backward[..3], [255, 254, 253]);
        assert_eq!(backward[767], 0);
    }

    #[test]
    fn continue_key_is_sixteen_hex_chars() {
        let dir = std::env::temp_dir().join(format!("a10-continue-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let video = dir.join("v.mkv");
        std::fs::write(&video, b"x").unwrap();
        let metadata = std::fs::metadata(&video).unwrap();
        let key = continue_key(&video, &metadata).expect("key");
        assert_eq!(key.len(), 16);
        assert!(key.chars().all(|ch| ch.is_ascii_hexdigit()));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn absolute_resolves_symlinked_temporary_directories() {
        // `std::env::temp_dir()` on macOS is `/var/folders/...`, whose `/var` is a
        // symlink to `/private/var`; A6 hit exactly this.
        let resolved = absolute(&std::env::temp_dir()).expect("resolve");
        assert!(resolved.is_absolute());
        assert!(
            !resolved.starts_with("/var/") || resolved.starts_with("/private/var/"),
            "{resolved:?} still starts at the symlink"
        );
    }

    #[test]
    fn bootstrap_seeds_the_directory_the_corpus_expects() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .expect("repo root")
            .to_path_buf();
        let golden = root.join("fixtures/db/user-state.db");
        if !golden.exists() {
            return;
        }
        let data = std::env::temp_dir().join(format!("a10-bootstrap-{}", std::process::id()));
        let jpeg =
            std::fs::read(root.join("fixtures/http-corpus/assets/cover.jpg")).expect("asset");
        let notes = Bootstrap { tiny_jpeg: jpeg }
            .prepare(&root, &data, &golden)
            .expect("prepare");
        assert!(!notes.is_empty());
        for expected in [
            "browser.db",
            "config.json",
            "backups/corpus-restore.db",
            "backups/corpus-upload.db",
            "covers/4bcf61ea241051a2.jpg",
            "fonts/SourceHanSansCN-Bold.ttf",
            "fonts/CorpusDeleteMe.ttf",
            "releases/previous",
            "releases/1.1.00/VERSION",
        ] {
            assert!(data.join(expected).exists(), "{expected} missing");
        }
        let config = std::fs::read_to_string(data.join("config.json")).unwrap();
        assert!(
            !config.contains("auth_password_hash"),
            "the corpus registers the admin itself"
        );
        let connection = rusqlite::Connection::open(data.join("backups/corpus-upload.db")).unwrap();
        let count: i64 = connection
            .query_row("SELECT COUNT(*) FROM movies", [], |row| row.get(0))
            .unwrap();
        assert_eq!(
            count, 0,
            "the upload fixture must be structurally valid but empty"
        );
        std::fs::remove_dir_all(&data).ok();
    }
}
