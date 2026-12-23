//! `user_state.save_progress_with_watched` and the watched-state rules shared with the
//! tag commands (`database.py:1316-1371`, DIFF-018).

use mt_store::sql::{duration_seconds_for_progress, py_int};
use rusqlite::Transaction;
use serde_json::json;
use storage_api::args::{SaveProgress, CHOSEN_COVER};
use storage_api::StoragedError;

use super::moves::IS_SCRAPED;
use super::{optional, run, Outcome};
use crate::error::sqlite_error;

const WEB_USER_ID: &str = "web";
/// The tag of movies that were watched.
pub(super) const WATCHED: &str = "watched";
const WATCHED_THRESHOLD: f64 = 0.9;
const CONTINUE_WATCHING_MIN_SECONDS: f64 = 60.0;
const TICKS_PER_SECOND: f64 = 10_000_000.0;

/// `save_progress`. An unknown movie is a normal answer, because the public route
/// returns that dict with status 200.
pub fn save_progress(tx: &Transaction<'_>, args: &SaveProgress) -> Result<Outcome, StoragedError> {
    // The column accepts REAL and TEXT values, so an INTEGER read would fail on them.
    let movie: Option<(Option<String>, Option<f64>)> = optional(tx.query_row(
        "SELECT content_role, CAST(duration AS REAL) FROM movies WHERE id=?",
        [args.movie_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ))?;
    let Some((role, stored)) = movie else {
        return Ok(Outcome::new(
            json!({ "ok": false, "error": "Movie not found" }),
            0,
        ));
    };
    let duration = args
        .duration
        .filter(|value| *value != 0.0)
        .or(stored)
        .unwrap_or(0.0);
    if role.as_deref() == Some("special") {
        let rows = run(
            tx,
            "UPDATE user_data \
             SET playback_position_ticks=0, play_count=0, played=0, \
             last_played_date=NULL, updated_at=datetime('now') \
             WHERE user_id=? AND item_id=?",
            rusqlite::params![WEB_USER_ID, args.movie_id.to_string()],
        )?;
        return Ok(Outcome::new(
            json!({
                "ok": true, "ignored": true, "played": false,
                "position": 0, "duration": duration, "progress_percent": 0,
            }),
            rows,
        ));
    }

    let position = args.position.max(0.0);
    let total = duration_seconds_for_progress(duration, position);
    let played = total > 0.0 && position / total >= WATCHED_THRESHOLD;
    let recent = position > CONTINUE_WATCHING_MIN_SECONDS || played;
    let ticks = if played {
        0
    } else {
        py_int(position * TICKS_PER_SECOND)
    };
    write_progress(tx, args.movie_id, ticks, played, recent)?;
    let percent = if played {
        json!(100)
    } else if total != 0.0 {
        json!(position / total * 100.0)
    } else {
        json!(0)
    };
    Ok(Outcome::new(
        json!({
            "ok": true, "played": played, "position": position,
            "duration": total, "progress_percent": percent,
        }),
        1,
    ))
}

fn write_progress(
    tx: &Transaction<'_>,
    movie_id: i64,
    ticks: i64,
    played: bool,
    recent: bool,
) -> Result<(), StoragedError> {
    run(
        tx,
        "INSERT INTO user_data (user_id, item_id, playback_position_ticks, play_count, \
         is_favorite, played, last_played_date, updated_at) \
         VALUES (?1,?2,?3,?4,0,?4,CASE WHEN ?5 THEN datetime('now') ELSE NULL END,datetime('now')) \
         ON CONFLICT(user_id,item_id) DO UPDATE SET \
           playback_position_ticks=excluded.playback_position_ticks, \
           play_count=CASE WHEN excluded.played=1 AND user_data.played=0 \
             THEN user_data.play_count+1 ELSE user_data.play_count END, \
           played=CASE WHEN excluded.played=1 THEN 1 ELSE user_data.played END, \
           last_played_date=CASE WHEN ?5 THEN datetime('now') ELSE user_data.last_played_date END, \
           updated_at=datetime('now')",
        rusqlite::params![WEB_USER_ID, movie_id.to_string(), ticks, played, recent],
    )?;
    if played {
        run(
            tx,
            "INSERT OR IGNORE INTO tags (movie_id, tag, created_at) \
             VALUES (?,'watched',datetime('now'))",
            [movie_id],
        )?;
    }
    Ok(())
}

/// Makes "not watched" stick for one movie: readers also treat `played` and a stored
/// position past the threshold as watched. A smaller position is kept.
pub fn clear_watched(tx: &Transaction<'_>, movie_id: i64) -> Result<(), StoragedError> {
    let item = movie_id.to_string();
    let row: Option<(i64, Option<f64>)> = optional(tx.query_row(
        "SELECT u.playback_position_ticks, CAST(m.duration AS REAL) \
         FROM user_data u JOIN movies m ON m.id=?1 \
         WHERE u.user_id=?2 AND u.item_id=?3",
        rusqlite::params![movie_id, WEB_USER_ID, item],
        |row| Ok((row.get::<_, Option<i64>>(0)?.unwrap_or(0), row.get(1)?)),
    ))?;
    let Some((ticks, duration)) = row else {
        return Ok(());
    };
    let position = ticks as f64 / TICKS_PER_SECOND;
    let total = duration_seconds_for_progress(duration.unwrap_or(0.0), position);
    let finished = total > 0.0 && position / total >= WATCHED_THRESHOLD;
    run(
        tx,
        "UPDATE user_data SET played=0, playback_position_ticks=?, updated_at=datetime('now') \
         WHERE user_id=? AND item_id=? AND (played!=0 OR playback_position_ticks!=?1)",
        rusqlite::params![if finished { 0 } else { ticks }, WEB_USER_ID, item],
    )?;
    Ok(())
}

/// A cover the user has chosen, as a predicate on `movies`. Scraped ones are keys as well, and
/// have an address. An upload has none, and what was chosen by address has a key of its own.
///
/// Before DIFF-134 the latter looked like a scraped one, which only a movie without a match
/// cannot have. Python stored the path of a picked picture as an address; a later scan may
/// have replaced the key, so whatever is there stays.
pub(super) fn has_chosen_cover() -> String {
    format!(
        "COALESCE(cover_local!='' AND (instr(cover_remote, '/')=1 \
           OR instr(cover_local, '/')=0 AND (COALESCE(cover_remote, '')='' \
             OR cover_local LIKE '{CHOSEN_COVER}%' OR NOT {IS_SCRAPED})), 0)"
    )
}

/// Whether a movie was played, by the web player or according to the user.
pub(super) fn has_progress(tx: &Transaction<'_>, movie_id: i64) -> Result<bool, StoragedError> {
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM user_data WHERE item_id=CAST(?1 AS TEXT) \
             AND (playback_position_ticks!=0 OR play_count!=0 OR played!=0)) \
         OR EXISTS(SELECT 1 FROM tags WHERE movie_id=?1 AND tag='{WATCHED}')"
    );
    exists(tx, &sql, movie_id)
}

/// Whether a movie has progress, tags (favorites are one) or categories.
pub(super) fn is_in_use(tx: &Transaction<'_>, movie_id: i64) -> Result<bool, StoragedError> {
    let sql = "SELECT EXISTS(SELECT 1 FROM user_data WHERE item_id=CAST(?1 AS TEXT) \
             AND (playback_position_ticks!=0 OR play_count!=0 OR is_favorite!=0 OR played!=0)) \
         OR EXISTS(SELECT 1 FROM tags WHERE movie_id=?1) \
         OR EXISTS(SELECT 1 FROM categories, json_each( \
             CASE WHEN json_valid(movie_ids) THEN movie_ids ELSE '[]' END) AS member \
             WHERE CAST(member.value AS TEXT)=CAST(?1 AS TEXT))";
    exists(tx, sql, movie_id)
}

pub(super) fn exists(
    tx: &Transaction<'_>,
    sql: &str,
    movie_id: i64,
) -> Result<bool, StoragedError> {
    tx.prepare_cached(sql)
        .and_then(|mut statement| statement.query_row([movie_id], |row| row.get(0)))
        .map_err(sqlite_error)
}
