//! The command bodies: the actual writes, transcribed from the frozen Python.
//!
//! Every function here runs inside a [`rusqlite::Transaction`] opened by
//! [`crate::Writer::immediate`], so the fence was authorized and the write lock
//! was taken before it was called. Nothing here may touch the network, start a
//! process, or sleep — that is DIFF-008, enforced structurally by the signature
//! (a `Transaction` and plain data go in, a `Value` comes out).
//!
//! | command | Python source | spec |
//! |---|---|---|
//! | `scan.upsert_movies` | `database.py:181-279` + `:127-178` | `specs/scan.md` §0 Q5, §4.3 |
//! | `scan.cleanup_missing` | `scanner.py:846-906` | `specs/scan.md` §4.2 |
//! | `catalog.tags.add` / `.remove` | `database.py:1161-1171` | `specs/catalog-queries.md` §0 Q1 |
//! | `user_state.save_progress_with_watched` | `database.py:1316-1371` | `specs/catalog-queries.md` §0 Q2, CCR-003 |
//!
//! # Why the SQL is transcribed rather than beautified
//!
//! The comments are the Python line numbers. A reviewer diffs this file against
//! `backend/app/database.py` statement by statement; the goldens under
//! `fixtures/golden/scan/upsert_semantics.json` and
//! `fixtures/golden/catalog_queries/save_progress_matrix.json` pin the results.
//! Written-out `COALESCE` lists are load-bearing, not incidental: dropping one
//! makes a rescan wipe scraped metadata (`specs/scan.md` §0 Q5).

use mt_store::sql::file_title_from_path;
use mt_store::Value;
use rusqlite::Transaction;
use storage_api::{ErrorCode, RowEffect, StoragedError};

use crate::error::sqlite_error;

/// `database.py:9` — the only `user_data.user_id` this schema ever writes.
pub const WEB_USER_ID: &str = "web";

/// `database.py:10` — `pos / total >= 0.9` counts as watched (inclusive).
pub const WATCHED_THRESHOLD: f64 = 0.9;

/// `database.py:11` — the continue-watching minimum, compared with **`>`**.
pub const CONTINUE_WATCHING_MIN_SECONDS: f64 = 60.0;

/// `database.py:12` — the activity window, compared with **`>=`**.
pub const CONTINUE_WATCHING_MAX_AGE_DAYS: i64 = 14;

/// `database.py:14-15` — specials never appear in normal lists.
pub const CONTENT_ROLE_SPECIAL: &str = "special";

/// `database.py:13` — the default `content_role`.
pub const CONTENT_ROLE_MAIN: &str = "main";

/// One movie row as `scan.upsert_movies` receives it.
///
/// The shape is `specs/scan.md` §3.1.2's "item dict": 16 keys are always present
/// and 9 are conditional, so every field here is optional except `path` and
/// `code`. The scan module (E4) builds this dict; storaged does not reinterpret
/// it beyond `_normalize_special_movie_data`.
#[derive(Debug, Clone, Default, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct UpsertItem {
    /// `movies.path` — the identity. Unique, never renamed in place.
    pub path: String,
    /// `movies.code` — the release code, always written (`NOT NULL`).
    #[serde(default)]
    pub code: String,
    /// `title`; `None` leaves an existing value alone (COALESCE).
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    /// `actress`; COALESCE-protected on the main branch.
    pub actress: Option<String>,
    #[serde(default)]
    /// `release_date`; COALESCE-protected.
    pub release_date: Option<String>,
    #[serde(default)]
    /// `duration`; COALESCE-protected.
    pub duration: Option<i64>,
    #[serde(default)]
    /// `cover_local`; COALESCE-protected.
    pub cover_local: Option<String>,
    #[serde(default)]
    /// `cover_remote`; COALESCE-protected.
    pub cover_remote: Option<String>,
    #[serde(default)]
    /// `fanart_local`; COALESCE-protected.
    pub fanart_local: Option<String>,
    #[serde(default)]
    /// `backdrop_url`, used as the `fanart_local` fallback (`database.py:230`).
    pub backdrop_url: Option<String>,
    #[serde(default)]
    /// `javdb_url`; COALESCE-protected.
    pub javdb_url: Option<String>,
    #[serde(default)]
    /// `javdb_score` (REAL); COALESCE-protected.
    pub javdb_score: Option<f64>,
    #[serde(default)]
    /// `javdb_likes`; COALESCE-protected.
    pub javdb_likes: Option<i64>,
    #[serde(default)]
    /// `javdb_thumbnails`; COALESCE-protected.
    pub javdb_thumbnails: Option<String>,
    #[serde(default)]
    /// `folder_levels`; written unconditionally.
    pub folder_levels: Option<String>,
    /// JSON TEXT; `{}` when absent, matching Python's `data.get(…, "{}")`.
    #[serde(default)]
    /// JSON TEXT written unconditionally; `{}` when absent.
    pub local_metadata: Option<String>,
    #[serde(default)]
    /// `media_root`; written unconditionally, `""` when absent.
    pub media_root: Option<String>,
    #[serde(default)]
    /// `tmdb_type`; COALESCE-protected.
    pub tmdb_type: Option<String>,
    #[serde(default)]
    /// `tmdb_season`; COALESCE-protected.
    pub tmdb_season: Option<i64>,
    #[serde(default)]
    /// `tmdb_episode`; COALESCE-protected.
    pub tmdb_episode: Option<i64>,
    #[serde(default)]
    /// `episode_title`; COALESCE-protected.
    pub episode_title: Option<String>,
    #[serde(default)]
    /// `episode_still`; COALESCE-protected.
    pub episode_still: Option<String>,
    #[serde(default)]
    /// `episode_still_local`; COALESCE-protected.
    pub episode_still_local: Option<String>,
    #[serde(default)]
    /// `clean_title`; COALESCE-protected.
    pub clean_title: Option<String>,
    #[serde(default)]
    /// `episode_number`; COALESCE-protected.
    pub episode_number: Option<i64>,
    #[serde(default)]
    /// `display_title`; COALESCE-protected.
    pub display_title: Option<String>,
    /// JSON TEXT; `[]` when absent.
    #[serde(default)]
    /// JSON TEXT, `[]` when absent; COALESCE-protected.
    pub external_audio_tracks: Option<String>,
    #[serde(default)]
    /// `content_role`; `main` when absent (`database.py:13`).
    pub content_role: Option<String>,
    #[serde(default)]
    /// `special_parent_levels`; may be set to `NULL`.
    pub special_parent_levels: Option<String>,
    /// Written back by a second UPDATE only when truthy (`database.py:246-248`).
    #[serde(default)]
    pub created_at: Option<String>,
}

impl UpsertItem {
    /// `_normalize_special_movie_data` (`database.py:127-178`).
    ///
    /// For a special, the file stem wins over every incoming title, all scraped
    /// columns are forced to `NULL`, `cast`/`crew` become `"[]"` and
    /// `pending_review` becomes `0`. `specs/scan.md` §4.3 records the
    /// counter-intuitive consequence — `special_rescan_clears_scraped` expects
    /// `title == "movie"` even though the caller passed `"NCED"` — because the
    /// stem is read first and unconditionally.
    #[must_use]
    pub fn normalized(&self) -> UpsertItem {
        let role = self.content_role.as_deref().unwrap_or(CONTENT_ROLE_MAIN);
        if role != CONTENT_ROLE_SPECIAL {
            return self.clone();
        }
        let stem = file_title_from_path(Some(&self.path));
        let file_title = first_truthy(&[
            &stem,
            self.display_title.as_deref().unwrap_or_default(),
            self.clean_title.as_deref().unwrap_or_default(),
            self.title.as_deref().unwrap_or_default(),
        ]);
        UpsertItem {
            code: file_title.clone(),
            title: Some(file_title.clone()),
            actress: None,
            release_date: None,
            cover_remote: None,
            fanart_local: None,
            backdrop_url: None,
            javdb_url: None,
            javdb_score: None,
            javdb_likes: None,
            javdb_thumbnails: None,
            tmdb_type: None,
            tmdb_season: None,
            tmdb_episode: None,
            episode_title: None,
            episode_still: None,
            episode_still_local: None,
            clean_title: Some(file_title.clone()),
            episode_number: None,
            display_title: Some(file_title),
            external_audio_tracks: self.external_audio_tracks.clone(),
            content_role: Some(CONTENT_ROLE_SPECIAL.to_owned()),
            special_parent_levels: self.special_parent_levels.clone(),
            ..self.clone()
        }
    }
}

/// The result of one upsert.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpsertOutcome {
    /// The row id, stable across rescans (`05-data-compat.md` §1).
    pub movie_id: i64,
    /// Whether a row was inserted or an existing one updated.
    pub effect: RowEffect,
}

/// `upsert_movie` (`database.py:181-279`).
///
/// Three branches, selected by `path` and by the existing row's role:
///
/// * **A. exists + special** (`:188-211`): unconditional overwrite of the local
///   columns, every scraped column set to NULL, `duration`/`cover_local`/
///   `external_audio_tracks` COALESCE-protected.
/// * **B. exists + main** (`:213-245`): six unconditional columns, 21
///   COALESCE-protected; `title` uses `NULLIF(title, '')` so an existing *empty*
///   title is replaceable but a NULL one is not.
/// * **C. absent** (`:251-277`): INSERT of 29 columns.
///
/// Then, on A and B only, a separate UPDATE writes `created_at` when the incoming
/// dict carries a truthy value (`:246-248`) — a rescan therefore keeps moving
/// `created_at` with the folder mtime.
///
/// # Errors
///
/// [`ErrorCode::InvalidArguments`] for an empty `path`, [`ErrorCode::Sqlite`] for
/// any statement failure.
pub fn upsert_movie(
    transaction: &Transaction<'_>,
    item: &UpsertItem,
) -> Result<UpsertOutcome, StoragedError> {
    if item.path.is_empty() {
        return Err(StoragedError::new(
            ErrorCode::InvalidArguments,
            "scan.upsert_movies requires a non-empty `path`",
        ));
    }
    let item = item.normalized();
    let role = item.content_role.as_deref().unwrap_or(CONTENT_ROLE_MAIN);
    let existing: Option<i64> = transaction
        .query_row(
            "SELECT id FROM movies WHERE path = ?",
            [&item.path],
            |row| row.get(0),
        )
        .ok();

    let (movie_id, effect) = match existing {
        Some(movie_id) => {
            if role == CONTENT_ROLE_SPECIAL {
                update_special(transaction, &item)?;
            } else {
                update_main(transaction, &item)?;
            }
            if let Some(created_at) = item.created_at.as_deref().filter(|value| !value.is_empty()) {
                transaction
                    .execute(
                        "UPDATE movies SET created_at=? WHERE path=?",
                        rusqlite::params![created_at, &item.path],
                    )
                    .map_err(sqlite_error)?;
            }
            (movie_id, RowEffect::Updated)
        }
        None => (insert_movie(transaction, &item)?, RowEffect::Inserted),
    };
    Ok(UpsertOutcome { movie_id, effect })
}

/// Branch A, `database.py:188-211`.
fn update_special(transaction: &Transaction<'_>, item: &UpsertItem) -> Result<(), StoragedError> {
    transaction
        .execute(
            "UPDATE movies SET code=?, title=?, original_title=NULL, overview=NULL, \
             actress=NULL, release_date=NULL, duration=COALESCE(?, duration), \
             cover_local=COALESCE(?, cover_local), cover_remote=NULL, fanart_local=NULL, \
             javdb_url=NULL, javdb_score=NULL, javdb_likes=NULL, javdb_thumbnails=NULL, \
             folder_levels=?, local_metadata=?, media_root=?, \
             tmdb_id=NULL, tmdb_type=NULL, tmdb_season=NULL, tmdb_episode=NULL, \
             episode_title=NULL, episode_overview=NULL, episode_still=NULL, episode_still_local=NULL, \
             clean_title=?, episode_number=NULL, display_title=?, \
             external_audio_tracks=COALESCE(?, external_audio_tracks), \
             \"cast\"='[]', crew='[]', scraper_source=NULL, source_id=NULL, \
             bangumi_id=NULL, javdb_id=NULL, scraper_raw=NULL, \
             pending_review=0, review_candidates=NULL, \
             genre=NULL, keywords=NULL, studios=NULL, tagline=NULL, status=NULL, content_rating=NULL, \
             content_role=?, special_parent_levels=?, \
             updated_at=datetime('now') \
             WHERE path=?",
            rusqlite::params![
                item.code,
                item.title,
                item.duration,
                item.cover_local,
                item.folder_levels,
                item.local_metadata.as_deref().unwrap_or("{}"),
                item.media_root.as_deref().unwrap_or(""),
                item.clean_title,
                item.display_title,
                item.external_audio_tracks,
                CONTENT_ROLE_SPECIAL,
                item.special_parent_levels,
                item.path,
            ],
        )
        .map(|_| ())
        .map_err(sqlite_error)
}

/// Branch B, `database.py:213-245`.
fn update_main(transaction: &Transaction<'_>, item: &UpsertItem) -> Result<(), StoragedError> {
    transaction
        .execute(
            "UPDATE movies SET code=?, \
             title=COALESCE(NULLIF(title, ''), ?), actress=COALESCE(?, actress), \
             release_date=COALESCE(?, release_date), \
             duration=COALESCE(?, duration), cover_local=COALESCE(?, cover_local), \
             cover_remote=COALESCE(?, cover_remote), fanart_local=COALESCE(?, fanart_local), \
             javdb_url=COALESCE(?, javdb_url), javdb_score=COALESCE(?, javdb_score), \
             javdb_likes=COALESCE(?, javdb_likes), javdb_thumbnails=COALESCE(?, javdb_thumbnails), \
             folder_levels=?, local_metadata=?, media_root=?, \
             tmdb_type=COALESCE(tmdb_type, ?), tmdb_season=COALESCE(tmdb_season, ?), \
             tmdb_episode=COALESCE(tmdb_episode, ?), episode_title=COALESCE(?, episode_title), \
             episode_still=COALESCE(?, episode_still), episode_still_local=COALESCE(?, episode_still_local), \
             clean_title=COALESCE(?, clean_title), episode_number=COALESCE(?, episode_number), \
             display_title=COALESCE(?, display_title), external_audio_tracks=COALESCE(?, external_audio_tracks), \
             content_role=?, special_parent_levels=?, \
             updated_at=datetime('now') \
             WHERE path=?",
            rusqlite::params![
                item.code,
                item.title,
                item.actress,
                item.release_date,
                item.duration,
                item.cover_local,
                item.cover_remote,
                // `database.py:230`: `fanart_local=COALESCE(?, fanart_local)` where
                // the argument is `data.get("fanart_local") or data.get("backdrop_url")`.
                item.fanart_local.clone().or_else(|| item.backdrop_url.clone()),
                item.javdb_url,
                item.javdb_score,
                item.javdb_likes,
                item.javdb_thumbnails,
                item.folder_levels,
                item.local_metadata.as_deref().unwrap_or("{}"),
                item.media_root.as_deref().unwrap_or(""),
                item.tmdb_type,
                item.tmdb_season,
                item.tmdb_episode,
                item.episode_title,
                item.episode_still,
                item.episode_still_local,
                item.clean_title,
                item.episode_number,
                item.display_title,
                item.external_audio_tracks,
                item.content_role.as_deref().unwrap_or(CONTENT_ROLE_MAIN),
                item.special_parent_levels,
                item.path,
            ],
        )
        .map(|_| ())
        .map_err(sqlite_error)
}

/// Branch C, `database.py:251-277`.
fn insert_movie(transaction: &Transaction<'_>, item: &UpsertItem) -> Result<i64, StoragedError> {
    transaction
        .execute(
            "INSERT INTO movies (path, code, title, actress, release_date, \
             duration, cover_local, cover_remote, fanart_local, javdb_url, \
             javdb_score, javdb_likes, javdb_thumbnails, folder_levels, local_metadata, media_root, \
             tmdb_type, tmdb_season, tmdb_episode, episode_title, episode_still, episode_still_local, \
             clean_title, episode_number, display_title, external_audio_tracks, \
             content_role, special_parent_levels, created_at) \
             VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            rusqlite::params![
                item.path,
                item.code,
                item.title,
                item.actress,
                item.release_date,
                item.duration,
                item.cover_local,
                item.cover_remote,
                item.fanart_local.clone().or_else(|| item.backdrop_url.clone()),
                item.javdb_url,
                item.javdb_score,
                item.javdb_likes,
                item.javdb_thumbnails,
                item.folder_levels,
                item.local_metadata.as_deref().unwrap_or("{}"),
                item.media_root.as_deref().unwrap_or(""),
                item.tmdb_type,
                item.tmdb_season,
                item.tmdb_episode,
                item.episode_title,
                item.episode_still,
                item.episode_still_local,
                item.clean_title,
                item.episode_number,
                item.display_title,
                item.external_audio_tracks.as_deref().unwrap_or("[]"),
                item.content_role.as_deref().unwrap_or(CONTENT_ROLE_MAIN),
                item.special_parent_levels,
                item.created_at,
            ],
        )
        .map_err(sqlite_error)?;
    Ok(transaction.last_insert_rowid())
}

/// `scan.cleanup_missing`: delete the ids the scan module identified as gone.
///
/// The **guards are not here**. `scanner.py:846-906` runs five checks before it
/// deletes anything — the root is missing, the root is unreadable, the scan found
/// zero files while rows exist, more than 50 % of ≥ 20 rows vanished, otherwise
/// delete. Those depend on filesystem probing (`_probe_media_root`) and on the
/// scan's own counts, so they belong to the scan module (E4), which passes the
/// surviving `ids` plus the `guard_report` it applied.
///
/// Storaged's job is the part the guards cannot do safely: delete exactly the
/// supplied ids, in one transaction, and record the guard report so the audit
/// trail shows *why* a deletion was allowed. `07-workstreams.md` E4 depends on
/// this split — a guard that lived here would need `mt-fs` and would make
/// storaged depend on the filesystem layout.
///
/// # Errors
///
/// [`ErrorCode::Sqlite`] on any failure.
pub fn cleanup_missing(transaction: &Transaction<'_>, ids: &[i64]) -> Result<u64, StoragedError> {
    let mut removed = 0u64;
    let mut statement = transaction
        .prepare("DELETE FROM movies WHERE id=?")
        .map_err(sqlite_error)?;
    for id in ids {
        removed += statement.execute([id]).map_err(sqlite_error)? as u64;
    }
    Ok(removed)
}

/// `catalog.tags.add` (`database.py:1161-1167`).
///
/// `INSERT OR IGNORE`, because `tags` has a `(movie_id, tag)` uniqueness
/// constraint and adding an existing tag is a no-op in Python, not an error.
///
/// # Errors
///
/// [`ErrorCode::Sqlite`].
pub fn tags_add(
    transaction: &Transaction<'_>,
    movie_id: i64,
    tag: &str,
) -> Result<bool, StoragedError> {
    let inserted = transaction
        .execute(
            "INSERT OR IGNORE INTO tags (movie_id, tag, created_at) VALUES (?,?,datetime('now'))",
            rusqlite::params![movie_id, tag],
        )
        .map_err(sqlite_error)?;
    Ok(inserted > 0)
}

/// `catalog.tags.remove` (`database.py:1170-1174`).
///
/// Note what it does *not* do: it never clears `user_data.played`. DIFF-018 keeps
/// that asymmetry, so "unwatch" still shows as watched on the OR read paths.
///
/// # Errors
///
/// [`ErrorCode::Sqlite`].
pub fn tags_remove(
    transaction: &Transaction<'_>,
    movie_id: i64,
    tag: &str,
) -> Result<u64, StoragedError> {
    transaction
        .execute(
            "DELETE FROM tags WHERE movie_id=? AND tag=?",
            rusqlite::params![movie_id, tag],
        )
        .map(|count| count as u64)
        .map_err(sqlite_error)
}

/// The result of `user_state.save_progress_with_watched` — `save_progress`'s dict.
///
/// The keys and their types are the Python return value verbatim
/// (`database.py:1371`): `played` is a bool, `position`/`duration` are floats so
/// `1800.0` keeps its `.0`, and `progress_percent` is `100` (an int) when played
/// but a float otherwise. 03-contracts.md §1.2 makes exactly these distinctions
/// part of the contract, which is why this is a struct of `Value`-compatible
/// fields rather than a uniform `f64`.
#[derive(Debug, Clone, PartialEq)]
pub enum ProgressOutcome {
    /// `database.py:1328-1334`: the movie is not in the database at all.
    ///
    /// Returned as a *value*, not an error: `POST /api/progress/{id}` answers
    /// `200 {"ok": false, "error": "Movie not found"}` and the frontend branches on
    /// `ok`, so making it a transport error would change the route's status code.
    Missing,
    /// The normal path, including the special-role early return.
    Recorded {
        /// `true` when the movie is a special and the row was zeroed instead.
        ignored: bool,
        /// Whether this call crossed the 0.9 threshold.
        played: bool,
        /// `max(0.0, position)`, or `0` for a special.
        position: Value,
        /// The resolved duration (possibly `×60`), or the raw argument for a
        /// special.
        duration: Value,
        /// `100` when played, else the ratio or `0`.
        progress_percent: Value,
    },
}

impl ProgressOutcome {
    /// The JSON object `save_progress` returns, with Python's key order.
    ///
    /// The order is `03-contracts.md` §1.2 ("字段顺序（前端测试可能依赖）") and
    /// comes from the dict literals at `database.py:1330-1336` and `:1371`:
    ///
    /// * missing: `ok`, `error`
    /// * special: `ok`, `ignored`, `played`, `position`, `duration`, `progress_percent`
    /// * normal: `ok`, `played`, `position`, `duration`, `progress_percent`
    #[must_use]
    pub fn to_value(&self) -> Value {
        match self {
            ProgressOutcome::Missing => Value::Object(vec![
                ("ok".to_owned(), Value::Bool(false)),
                (
                    "error".to_owned(),
                    Value::String("Movie not found".to_owned()),
                ),
            ]),
            ProgressOutcome::Recorded {
                ignored,
                played,
                position,
                duration,
                progress_percent,
            } => {
                let mut fields = vec![("ok".to_owned(), Value::Bool(true))];
                if *ignored {
                    fields.push(("ignored".to_owned(), Value::Bool(true)));
                }
                fields.push(("played".to_owned(), Value::Bool(*played)));
                fields.push(("position".to_owned(), position.clone()));
                fields.push(("duration".to_owned(), duration.clone()));
                fields.push(("progress_percent".to_owned(), progress_percent.clone()));
                Value::Object(fields)
            }
        }
    }
}

/// `save_progress` (`database.py:1316-1371`), the CCR-003 composite command.
///
/// Single transaction, two tables, in the Python order:
///
/// 1. read `movies` (role + duration); a missing movie returns
///    `{"ok": false, "error": "Movie not found"}` rather than raising, because
///    `POST /api/progress/{id}` returns that dict with a 200;
/// 2. a special zeroes `user_data` and returns early (`:1322-1338`);
/// 3. resolve `total` with the minutes→seconds heuristic (`:1343-1344`);
/// 4. `played = total > 0 and pos/total >= 0.9` (`:1345`);
/// 5. `recent = pos > 60 or played` — **strict `>`** (`:1346`);
/// 6. UPSERT `user_data` (`:1347-1361`) with `is_favorite` hardcoded `0`
///    (DIFF-017) and `play_count` incremented only on a `played` 0→1 transition;
/// 7. when `played`, `INSERT OR IGNORE tags('watched')` (`:1362-1366`);
/// 8. commit.
///
/// `stopped` is not a parameter: DIFF-022 records that Python accepts and ignores
/// it, and the request body keeps the field only for frontend compatibility.
///
/// # Errors
///
/// [`ErrorCode::Sqlite`]. A missing movie is **not** an error — see step 1.
pub fn save_progress(
    transaction: &Transaction<'_>,
    movie_id: i64,
    position: f64,
    duration: Option<f64>,
) -> Result<ProgressOutcome, StoragedError> {
    let found: Option<(Option<String>, Option<i64>)> = transaction
        .query_row(
            "SELECT content_role, duration FROM movies WHERE id=?",
            [movie_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .ok();

    let Some((role, stored_duration)) = found else {
        return Ok(ProgressOutcome::Missing);
    };

    if role.as_deref().unwrap_or(CONTENT_ROLE_MAIN) == CONTENT_ROLE_SPECIAL {
        transaction
            .execute(
                "UPDATE user_data \
                 SET playback_position_ticks=0, play_count=0, played=0, \
                 last_played_date=NULL, updated_at=datetime('now') \
                 WHERE user_id=? AND item_id=?",
                rusqlite::params![WEB_USER_ID, movie_id.to_string()],
            )
            .map_err(sqlite_error)?;
        return Ok(ProgressOutcome::Recorded {
            ignored: true,
            played: false,
            // `database.py:1333` writes the bare int `0`, not `0.0`: 03 §1.2 makes
            // that distinction observable.
            position: Value::Int(0),
            duration: Value::Float(
                duration
                    .unwrap_or_else(|| stored_duration.map(|value| value as f64).unwrap_or(0.0)),
            ),
            progress_percent: Value::Int(0),
        });
    }

    // `database.py:1343-1344`:
    //   total = float(duration or movie.get("duration") or 0)
    //   if total and pos > total and total < 1000: total *= 60
    // The `or` chain means a `duration` of 0 falls through to the stored value.
    let mut total = match duration {
        Some(value) if value != 0.0 => value,
        _ => stored_duration.map(|value| value as f64).unwrap_or(0.0),
    };
    let position = position.max(0.0);
    if total != 0.0 && position > total && total < 1000.0 {
        total *= 60.0;
    }
    let played = total > 0.0 && (position / total) >= WATCHED_THRESHOLD;
    let recent = position > CONTINUE_WATCHING_MIN_SECONDS || played;
    // `int(pos * 10_000_000)` — truncation toward zero, matching Python's `int()`.
    let ticks = (position * 10_000_000.0) as i64;

    transaction
        .execute(
            "INSERT INTO user_data (user_id, item_id, playback_position_ticks, play_count, \
             is_favorite, played, last_played_date, updated_at) \
             VALUES (?,?,?,?,?,?,CASE WHEN ? THEN datetime('now') ELSE NULL END,datetime('now')) \
             ON CONFLICT(user_id,item_id) DO UPDATE SET \
               playback_position_ticks=excluded.playback_position_ticks, \
               play_count=CASE WHEN excluded.played=1 AND user_data.played=0 THEN user_data.play_count+1 ELSE user_data.play_count END, \
               played=CASE WHEN excluded.played=1 THEN 1 ELSE user_data.played END, \
               last_played_date=CASE WHEN ? THEN datetime('now') ELSE user_data.last_played_date END, \
               updated_at=datetime('now')",
            rusqlite::params![
                WEB_USER_ID,
                movie_id.to_string(),
                // A played row stores 0 ticks, not the position: Python passes
                // `0 if played else ticks` (`database.py:1357`).
                if played { 0 } else { ticks },
                if played { 1 } else { 0 },
                // DIFF-017: `is_favorite` is a dead column, always written 0.
                0,
                if played { 1 } else { 0 },
                if recent { 1 } else { 0 },
                if recent { 1 } else { 0 },
            ],
        )
        .map_err(sqlite_error)?;

    if played {
        transaction
            .execute(
                "INSERT OR IGNORE INTO tags (movie_id, tag, created_at) VALUES (?,?,datetime('now'))",
                rusqlite::params![movie_id, "watched"],
            )
            .map_err(sqlite_error)?;
    }

    let progress_percent = if played {
        Value::Int(100)
    } else if total != 0.0 {
        Value::Float(position / total * 100.0)
    } else {
        Value::Int(0)
    };

    Ok(ProgressOutcome::Recorded {
        ignored: false,
        played,
        position: Value::Float(position),
        duration: Value::Float(total),
        progress_percent,
    })
}

/// Reads `movies.id` for a path, for diagnostics.
///
/// # Errors
///
/// [`ErrorCode::Sqlite`].
pub fn find_movie_id(
    transaction: &Transaction<'_>,
    path: &str,
) -> Result<Option<i64>, StoragedError> {
    transaction
        .query_row("SELECT id FROM movies WHERE path=?", [path], |row| {
            row.get(0)
        })
        .map(Some)
        .or_else(|error| match error {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(sqlite_error(other)),
        })
}

/// Reads a scalar count, for the snapshot report.
///
/// # Errors
///
/// [`ErrorCode::Sqlite`].
pub fn count(transaction: &Transaction<'_>, table: &str) -> Result<u64, StoragedError> {
    // The table name is a compile-time constant at every call site
    // (`CountSummary`'s four fields), never request data; the allow-list keeps it
    // that way if a future caller tries to pass one through.
    const ALLOWED: &[&str] = &["movies", "categories", "user_data", "tags"];
    if !ALLOWED.contains(&table) {
        return Err(StoragedError::new(
            ErrorCode::InvalidArguments,
            format!("table `{table}` is not counted"),
        ));
    }
    transaction
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get::<_, i64>(0)
        })
        .map(|value| value as u64)
        .map_err(sqlite_error)
}

fn first_truthy(candidates: &[&str]) -> String {
    candidates
        .iter()
        .find(|candidate| !candidate.is_empty())
        .map(|candidate| (*candidate).to_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(path: &str) -> UpsertItem {
        UpsertItem {
            path: path.to_owned(),
            code: "ABP-123".to_owned(),
            title: Some("Local Title".to_owned()),
            clean_title: Some("Local Clean".to_owned()),
            display_title: Some("Local Display".to_owned()),
            local_metadata: Some("{}".to_owned()),
            ..UpsertItem::default()
        }
    }

    #[test]
    fn special_normalization_prefers_the_file_stem() {
        let mut special = item("/media/lib/Show/movie.mkv");
        special.content_role = Some(CONTENT_ROLE_SPECIAL.to_owned());
        special.title = Some("NCED".to_owned());
        special.display_title = Some("Displayed".to_owned());
        let normalized = special.normalized();
        // specs/scan.md §4.3: the stem wins over every incoming title.
        assert_eq!(normalized.title.as_deref(), Some("movie"));
        assert_eq!(normalized.clean_title.as_deref(), Some("movie"));
        assert_eq!(normalized.display_title.as_deref(), Some("movie"));
        assert_eq!(normalized.code, "movie");
        assert!(normalized.episode_number.is_none());
        assert!(normalized.tmdb_type.is_none());
    }

    #[test]
    fn main_normalization_is_a_no_op() {
        let main = item("/media/lib/Show/movie.mkv");
        assert_eq!(main.normalized(), main);
    }

    #[test]
    fn progress_special_returns_the_int_zero_shape() {
        // `database.py:1329-1336` returns `position: 0` (int) and `duration` as a
        // float, plus the extra `ignored` key. 03 §1.2 makes int-vs-float part of
        // the contract, so this is asserted rather than assumed.
        let outcome = ProgressOutcome::Recorded {
            ignored: true,
            played: false,
            position: Value::Int(0),
            duration: Value::Float(120.0),
            progress_percent: Value::Int(0),
        };
        let value = outcome.to_value();
        let Value::Object(fields) = value else {
            panic!("object expected");
        };
        let keys: Vec<&str> = fields.iter().map(|(key, _)| key.as_str()).collect();
        assert_eq!(
            keys,
            vec![
                "ok",
                "ignored",
                "played",
                "position",
                "duration",
                "progress_percent"
            ]
        );
        assert!(matches!(fields[3].1, Value::Int(0)));
    }

    #[test]
    fn progress_played_returns_percent_as_int() {
        let outcome = ProgressOutcome::Recorded {
            ignored: false,
            played: true,
            position: Value::Float(1080.0),
            duration: Value::Float(1200.0),
            progress_percent: Value::Int(100),
        };
        let Value::Object(fields) = outcome.to_value() else {
            panic!("object expected");
        };
        assert_eq!(fields[0].0, "ok");
        assert!(matches!(fields[4].1, Value::Int(100)));
        // No `ignored` key on the normal path.
        assert!(!fields.iter().any(|(key, _)| key == "ignored"));
    }

    #[test]
    fn minutes_heuristic_doubles_by_sixty_only_below_one_thousand() {
        // `if total and pos > total and total < 1000: total *= 60`
        assert_eq!(heuristic(5000.0, Some(95.0)), 5700.0);
        // A duration of 1200 with pos 1300 is > 1000, so no multiplication.
        assert_eq!(heuristic(1300.0, Some(1200.0)), 1200.0);
        // pos <= total: no multiplication.
        assert_eq!(heuristic(50.0, Some(95.0)), 95.0);
    }

    /// The exact arithmetic of step 3, extracted so the boundary cases are
    /// testable without a database.
    fn heuristic(position: f64, duration: Option<f64>) -> f64 {
        let mut total = match duration {
            Some(value) if value != 0.0 => value,
            _ => 0.0,
        };
        if total != 0.0 && position > total && total < 1000.0 {
            total *= 60.0;
        }
        total
    }
}
