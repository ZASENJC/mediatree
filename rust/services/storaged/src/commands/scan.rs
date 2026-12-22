//! `scan.*`: `database.py:127-279` and the last step of `scanner.py:846-906`.
//!
//! The statements are transcribed column by column. Dropping one `COALESCE` makes a
//! rescan wipe scraped metadata; `tests/upsert_golden.rs` is what notices.

use mt_store::sql::file_title_from_path;
use rusqlite::Transaction;
use serde_json::json;
use storage_api::args::{CleanupMissing, UpsertItem, UpsertMovies};
use storage_api::{ErrorCode, RowEffect, Scope, StoragedError, MAX_UPSERT_ITEMS};

use super::{invalid, optional, run, Audit, Context, Outcome};
use crate::error::sqlite_error;

const SPECIAL: &str = "special";
const MAIN: &str = "main";

/// `scan.upsert_movies`.
pub fn upsert_movies(
    tx: &Transaction<'_>,
    args: &UpsertMovies,
    ctx: Context<'_>,
) -> Result<Outcome, StoragedError> {
    if args.items.len() > MAX_UPSERT_ITEMS {
        return Err(invalid(format!(
            "at most {MAX_UPSERT_ITEMS} items per request"
        )));
    }
    let mut ids = Vec::with_capacity(args.items.len());
    let mut effects = Vec::with_capacity(args.items.len());
    for item in &args.items {
        ctx.check_root(&item.media_root)?;
        check_path(&item.path, &item.media_root)?;
        let (id, effect) = upsert_movie(tx, item)?;
        ids.push(id);
        effects.push(effect);
    }
    let rows = ids.len() as u64;
    Ok(Outcome::new(
        json!({ "movie_ids": ids, "effects": effects }),
        rows,
    ))
}

/// Without this a scan of one library could rewrite another library's row by path.
pub(super) fn check_path(path: &str, media_root: &str) -> Result<(), StoragedError> {
    let root = Scope::library(media_root)?;
    let root = root.media_root().unwrap_or_default().trim_end_matches('/');
    let inside = path
        .replace('\\', "/")
        .strip_prefix(root)
        .is_some_and(|rest| rest.starts_with('/'));
    // `/a/../b/1.mkv` starts with `/a/`. A backslash can be part of a file name.
    let detour = |part: &str| matches!(part, "" | "." | "..");
    if !inside || path[root.len() + 1..].split('/').any(detour) {
        return Err(StoragedError::new(
            ErrorCode::ScopeMismatch,
            format!("`{path}` is not inside `{media_root}`"),
        ));
    }
    Ok(())
}

/// `upsert_movie` (`database.py:181-279`). A path keeps its row id forever: watch
/// progress and favorites hang off it.
pub fn upsert_movie(
    tx: &Transaction<'_>,
    item: &UpsertItem,
) -> Result<(i64, RowEffect), StoragedError> {
    if item.path.is_empty() {
        return Err(invalid("scan.upsert_movies requires a non-empty `path`"));
    }
    let item = &normalized(item);
    let existing: Option<i64> = optional(tx.query_row(
        "SELECT id FROM movies WHERE path = ?",
        [&item.path],
        |row| row.get(0),
    ))?;
    let Some(id) = existing else {
        return Ok((insert_movie(tx, item)?, RowEffect::Inserted));
    };
    if role(item) == SPECIAL {
        update_special(tx, item)?;
    } else {
        update_main(tx, item)?;
    }
    if let Some(created_at) = item.created_at.as_deref().filter(|value| !value.is_empty()) {
        run(
            tx,
            "UPDATE movies SET created_at=? WHERE id=?",
            rusqlite::params![created_at, id],
        )?;
    }
    Ok((id, RowEffect::Updated))
}

fn role(item: &UpsertItem) -> &str {
    item.content_role
        .as_deref()
        .filter(|role| !role.is_empty())
        .unwrap_or(MAIN)
}

fn fanart(item: &UpsertItem) -> Option<&str> {
    item.fanart_local
        .as_deref()
        .filter(|value| !value.is_empty())
        .or(item.backdrop_url.as_deref())
}

fn local_metadata(item: &UpsertItem) -> Option<&str> {
    match &item.local_metadata {
        Some(value) => value.as_deref(),
        None => Some("{}"),
    }
}

/// `_normalize_special_movie_data`: an extra is named after its file and carries no
/// scraped field, whatever the caller sent.
fn normalized(item: &UpsertItem) -> UpsertItem {
    if role(item) != SPECIAL {
        return item.clone();
    }
    let stem = file_title_from_path(Some(&item.path));
    let title = [
        Some(stem.as_str()),
        item.display_title.as_deref(),
        item.clean_title.as_deref(),
        item.title.as_deref(),
    ]
    .into_iter()
    .flatten()
    .find(|candidate| !candidate.is_empty())
    .unwrap_or_default()
    .to_owned();
    UpsertItem {
        path: item.path.clone(),
        code: title.clone(),
        title: Some(title.clone()),
        clean_title: Some(title.clone()),
        display_title: Some(title),
        duration: item.duration,
        cover_local: item.cover_local.clone(),
        folder_levels: item.folder_levels.clone(),
        local_metadata: item.local_metadata.clone(),
        media_root: item.media_root.clone(),
        external_audio_tracks: item.external_audio_tracks.clone(),
        content_role: item.content_role.clone(),
        special_parent_levels: item.special_parent_levels.clone(),
        created_at: item.created_at.clone(),
        ..UpsertItem::default()
    }
}

/// `database.py:188-211`: an extra keeps no scraped metadata.
fn update_special(tx: &Transaction<'_>, item: &UpsertItem) -> Result<(), StoragedError> {
    tx.execute(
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
                local_metadata(item),
                item.media_root,
                item.clean_title,
                item.display_title,
                item.external_audio_tracks.as_ref().and_then(Option::as_deref),
                SPECIAL,
                item.special_parent_levels,
                item.path,
            ],
        )
        .map(|_| ())
        .map_err(sqlite_error)
}

/// `database.py:213-245`, except that a title taken from the file name follows it when the
/// name is read differently than before (DIFF-116).
fn update_main(tx: &Transaction<'_>, item: &UpsertItem) -> Result<(), StoragedError> {
    tx.execute(
            "UPDATE movies SET code=?, \
             title=CASE WHEN scraper_source IS NULL AND title=clean_title AND clean_title<>? \
               THEN COALESCE(?, title) ELSE COALESCE(NULLIF(title, ''), ?) END, \
             actress=COALESCE(?, actress), \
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
                item.clean_title,
                item.title,
                item.title,
                item.actress,
                item.release_date,
                item.duration,
                item.cover_local,
                item.cover_remote,
                fanart(item),
                item.javdb_url,
                item.javdb_score,
                item.javdb_likes,
                item.javdb_thumbnails,
                item.folder_levels,
                local_metadata(item),
                item.media_root,
                item.tmdb_type,
                item.tmdb_season,
                item.tmdb_episode,
                item.episode_title,
                item.episode_still,
                item.episode_still_local,
                item.clean_title,
                item.episode_number,
                item.display_title,
                item.external_audio_tracks.as_ref().and_then(Option::as_deref),
                role(item),
                item.special_parent_levels,
                item.path,
            ],
        )
        .map(|_| ())
        .map_err(sqlite_error)
}

/// `database.py:251-277`.
fn insert_movie(tx: &Transaction<'_>, item: &UpsertItem) -> Result<i64, StoragedError> {
    tx.execute(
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
                fanart(item),
                item.javdb_url,
                item.javdb_score,
                item.javdb_likes,
                item.javdb_thumbnails,
                item.folder_levels,
                local_metadata(item),
                item.media_root,
                item.tmdb_type,
                item.tmdb_season,
                item.tmdb_episode,
                item.episode_title,
                item.episode_still,
                item.episode_still_local,
                item.clean_title,
                item.episode_number,
                item.display_title,
                match &item.external_audio_tracks {
                    Some(tracks) => tracks.as_deref(),
                    None => Some("[]"),
                },
                role(item),
                item.special_parent_levels,
                item.created_at,
            ],
        )
        .map_err(sqlite_error)?;
    Ok(tx.last_insert_rowid())
}

/// `scan.cleanup_missing`.
///
/// Deleting a row orphans its watch progress for good, so one id of another library
/// rejects the request before anything is removed.
pub fn cleanup_missing(
    tx: &Transaction<'_>,
    args: &CleanupMissing,
    ctx: Context<'_>,
) -> Result<Outcome, StoragedError> {
    ctx.check_root(&args.media_root)?;
    for id in &args.ids {
        let owner: Option<Option<String>> = optional(tx.query_row(
            "SELECT media_root FROM movies WHERE id=?",
            [id],
            |row| row.get(0),
        ))?;
        if owner.is_some_and(|owner| owner.as_deref() != Some(args.media_root.as_str())) {
            return Err(StoragedError::new(
                ErrorCode::ScopeMismatch,
                format!("movie {id} does not belong to `{}`", args.media_root),
            ));
        }
    }
    let mut removed = 0;
    for id in &args.ids {
        removed += run(
            tx,
            "DELETE FROM movies WHERE id=? AND media_root=?",
            rusqlite::params![id, args.media_root],
        )?;
    }
    let mut outcome = Outcome::new(json!({ "removed": removed }), removed);
    outcome.audit = Some(Audit {
        message: "scan.cleanup_missing executed",
        fields: vec![
            ("media_root", json!(args.media_root)),
            ("requested", json!(args.ids.len())),
            ("removed", json!(removed)),
            ("guard_report", json!(args.guard_report)),
        ],
    });
    Ok(outcome)
}

/// Rows from before libraries existed belong to none and no query shows them. Returns
/// whether the cleanup applied, and how many rows it removed (DIFF-009, `main.py:78-86`).
pub fn remove_rootless(tx: &Transaction<'_>) -> Result<(bool, u64), StoragedError> {
    use mt_store::migrate::media_root_cleanup::MEDIA_ROOT_EMPTY_DELETE;
    let configured: bool = tx
        .query_row("SELECT EXISTS(SELECT 1 FROM library_settings)", [], |row| {
            row.get(0)
        })
        .map_err(sqlite_error)?;
    if !configured {
        return Ok((false, 0));
    }
    Ok((true, run(tx, MEDIA_ROOT_EMPTY_DELETE, [])?))
}
