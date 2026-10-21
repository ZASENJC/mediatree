//! `get_recent_watched` and the six helpers it drives (`database.py:494-683`).
//!
//! This is the most intricate read in the catalog: it is a six-step algorithm,
//! not a single query.
//!
//! ```text
//! A. activity rows   — movies with progress > 60s OR played OR a watched tag,
//!                      whose last activity is within 14 days;
//! B. season siblings — for every *completed* activity row, all rows of the same
//!                      season (no 14-day window on this query — DIFF-028);
//! C. candidate pool  — incomplete rows with ticks > 60s and a last_played_date;
//! D. "next episode"  — for a season with a completed episode, the first
//!                      incomplete episode after the latest completed one;
//! E. sort + page     — by (sort date, updated_at, id) descending, then slice
//!                      with `max(0, …)` on both bounds (DIFF-024);
//! F. output          — drop `_`-prefixed internals, decorate, attach tags and
//!                      progress.
//! ```
//!
//! The `>` vs `>=` differences are load-bearing and each has a golden:
//! `ticks > 60s` (strict), the 14-day window `>=` (inclusive), and the
//! "completed" test `position / duration >= 0.9` (inclusive).

use std::collections::HashMap;
use std::path::Path;

use rusqlite::Connection;

use crate::pyjson::Value;
use crate::queries::movies::{decorate_local_episode_fields, MoviePage};
use crate::queries::{
    query_map, Param, QueryError, CONTINUE_WATCHING_MAX_AGE_DAYS, CONTINUE_WATCHING_MIN_SECONDS,
    TICKS_PER_SECOND, WATCHED_THRESHOLD, WEB_USER_ID,
};
use crate::row::{Column, Row};
use crate::sql::{
    duration_seconds_for_progress, folder_descendant_like, MAIN_CONTENT_WHERE_M,
    MOVIE_RESPONSE_COLUMNS_M,
};

/// The 35 columns plus the five derived `_`-prefixed ones (`database.py:546-552`).
fn recent_columns() -> Vec<Column> {
    let mut columns = crate::queries::movies::movie_columns_m().to_vec();
    columns.push(Column::integer("_playback_position_ticks"));
    columns.push(Column::integer("_played"));
    columns.push(Column::text("_last_played_date"));
    columns.push(Column::integer("_watched_tag"));
    columns.push(Column::text("_watched_tag_created_at"));
    columns
}

/// `CONTINUE_WATCHING_MIN_SECONDS * TICKS_PER_SECOND` — the strict lower bound
/// on `playback_position_ticks` for a candidate (`database.py:565`).
const MIN_CONTINUE_TICKS: i64 = CONTINUE_WATCHING_MIN_SECONDS * TICKS_PER_SECOND;

/// `database.py:563-683` — `get_recent_watched`.
///
/// `limit` and `offset` are clamped with `max(0, …)` **here**, unlike
/// `get_movies` which passes negatives to SQLite (DIFF-024). `total` is the size
/// of the candidate pool before paging.
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn get_recent_watched(
    conn: &Connection,
    media_root: &str,
    limit: i64,
    offset: i64,
) -> Result<MoviePage, QueryError> {
    let mut activity_where = format!(
        "WHERE {MAIN_CONTENT_WHERE_M} \
         AND (ud.playback_position_ticks>? OR ud.played=1 OR watched_tags.movie_id IS NOT NULL) \
         AND MAX(COALESCE(ud.last_played_date, ''), COALESCE(watched_tags.created_at, '')) \
             >= datetime('now', '-{CONTINUE_WATCHING_MAX_AGE_DAYS} days')"
    );
    let mut activity_params = vec![Param::Int(MIN_CONTINUE_TICKS)];
    if !media_root.is_empty() {
        activity_where.push_str(" AND m.media_root=?");
        activity_params.push(Param::text(media_root));
    }

    // A. activity rows.
    let mut movie_map: HashMap<i64, Row> = HashMap::new();
    let mut season_keys: Vec<SeasonKey> = Vec::new();
    for movie in fetch_continue_rows(conn, &activity_where, &activity_params)? {
        let (_position, completed) = continue_progress_state(&movie);
        let mut movie = movie;
        movie.set("_continue_completed", Value::Bool(completed));
        let id = movie.id().unwrap_or_default();
        if completed {
            if let Some(key) = season_group_key(&movie) {
                if !season_keys.contains(&key) {
                    season_keys.push(key);
                }
            }
        }
        movie_map.insert(id, movie);
    }

    // B. season siblings — deliberately *without* the 14-day window (DIFF-028).
    for key in &season_keys {
        let (siblings_where, siblings_params) = match key {
            SeasonKey::Tmdb {
                media_root,
                tmdb_id,
                tmdb_season,
            } => (
                format!(
                    "WHERE {MAIN_CONTENT_WHERE_M} AND m.media_root=? AND m.tmdb_id=? AND m.tmdb_season=?"
                ),
                vec![
                    Param::text(media_root),
                    Param::text(tmdb_id),
                    Param::text(tmdb_season),
                ],
            ),
            SeasonKey::Folder { media_root, folder } => (
                format!("WHERE {MAIN_CONTENT_WHERE_M} AND m.media_root=? AND m.folder_levels=?"),
                vec![Param::text(media_root), Param::text(folder)],
            ),
            SeasonKey::Path { media_root, parent } => (
                format!("WHERE {MAIN_CONTENT_WHERE_M} AND m.media_root=? AND m.path LIKE ? ESCAPE '\\'"),
                vec![
                    Param::text(media_root),
                    Param::text(folder_descendant_like(parent)),
                ],
            ),
        };
        for movie in fetch_continue_rows(conn, &siblings_where, &siblings_params)? {
            let (_position, completed) = continue_progress_state(&movie);
            let mut movie = movie;
            movie.set("_continue_completed", Value::Bool(completed));
            let id = movie.id().unwrap_or_default();
            movie_map.insert(id, movie);
        }
    }

    // C. candidate pool + season buckets.
    let mut candidates: HashMap<i64, Row> = HashMap::new();
    let mut seasons: HashMap<SeasonKey, Vec<i64>> = HashMap::new();
    let mut ordered_ids: Vec<i64> = movie_map.keys().copied().collect();
    ordered_ids.sort_unstable();
    for id in ordered_ids {
        let Some(movie) = movie_map.get(&id) else {
            continue;
        };
        let completed = matches!(movie.get("_continue_completed"), Some(Value::Bool(true)));
        let ticks = movie.integer("_playback_position_ticks").unwrap_or(0);
        let has_last_played = movie
            .text("_last_played_date")
            .is_some_and(|date| !date.is_empty());
        if has_last_played && ticks > MIN_CONTINUE_TICKS && !completed {
            add_continue_candidate(
                &mut candidates,
                movie.clone(),
                &continue_activity_date(movie),
            );
        }
        if let Some(key) = season_group_key(movie) {
            seasons.entry(key).or_default().push(id);
        }
    }

    // D. "watch the next episode" per season.
    let mut season_entries: Vec<(SeasonKey, Vec<i64>)> = seasons.into_iter().collect();
    season_entries.sort_by(|a, b| a.0.cmp(&b.0));
    for (_key, ids) in season_entries {
        let mut movies: Vec<Row> = ids
            .iter()
            .filter_map(|id| movie_map.get(id).cloned())
            .collect();
        movies.sort_by_key(episode_sort_key);
        let completed_indexes: Vec<usize> = movies
            .iter()
            .enumerate()
            .filter(|(_, movie)| {
                matches!(movie.get("_continue_completed"), Some(Value::Bool(true)))
            })
            .map(|(index, _)| index)
            .collect();
        if completed_indexes.is_empty() || completed_indexes.len() == movies.len() {
            continue;
        }
        let latest_completed_index = completed_indexes
            .iter()
            .copied()
            .max()
            .expect("non-empty completed indexes");
        let next_episode = movies
            .iter()
            .enumerate()
            .find(|(index, movie)| {
                *index > latest_completed_index
                    && !matches!(movie.get("_continue_completed"), Some(Value::Bool(true)))
            })
            .map(|(_, movie)| movie.clone())
            .or_else(|| {
                movies
                    .iter()
                    .find(|movie| {
                        !matches!(movie.get("_continue_completed"), Some(Value::Bool(true)))
                    })
                    .cloned()
            });
        let Some(next_episode) = next_episode else {
            continue;
        };
        let latest_completed_date = movies
            .iter()
            .filter(|movie| matches!(movie.get("_continue_completed"), Some(Value::Bool(true))))
            .map(continue_activity_date)
            .max()
            .unwrap_or_default();
        let sort_date = max_string(
            &continue_activity_date(&next_episode),
            &latest_completed_date,
        );
        add_continue_candidate(&mut candidates, next_episode, &sort_date);
    }

    // E. sort and page (`max(0, …)` — unlike `get_movies`).
    let mut ordered: Vec<Row> = candidates.into_values().collect();
    ordered.sort_by_key(|movie| std::cmp::Reverse(candidate_sort_key(movie)));
    let total = ordered.len();
    let safe_limit = usize::try_from(limit.max(0)).unwrap_or(usize::MAX);
    let safe_offset = usize::try_from(offset.max(0)).unwrap_or(usize::MAX);
    let paged: Vec<Row> = ordered
        .into_iter()
        .skip(safe_offset)
        .take(safe_limit)
        .collect();

    // F. strip the internals, decorate, attach.
    let mut movies: Vec<Row> = paged
        .into_iter()
        .map(|movie| {
            let mut public = movie;
            let internal: Vec<String> = public
                .fields()
                .iter()
                .filter(|(key, _)| key.starts_with('_'))
                .map(|(key, _)| key.clone())
                .collect();
            for key in internal {
                public.take(&key);
            }
            public
        })
        .collect();
    decorate_local_episode_fields(&mut movies);
    crate::queries::movies::attach_tags_and_progress(conn, &mut movies)?;
    Ok(MoviePage {
        movies,
        total: i64::try_from(total).unwrap_or(i64::MAX),
    })
}

/// `database.py:545-560` — `_fetch_continue_rows`.
fn fetch_continue_rows(
    conn: &Connection,
    where_sql: &str,
    params: &[Param],
) -> Result<Vec<Row>, QueryError> {
    let sql = format!(
        "SELECT {MOVIE_RESPONSE_COLUMNS_M}, \
         COALESCE(ud.playback_position_ticks, 0) AS _playback_position_ticks, \
         COALESCE(ud.played, 0) AS _played, \
         ud.last_played_date AS _last_played_date, \
         CASE WHEN watched_tags.movie_id IS NULL THEN 0 ELSE 1 END AS _watched_tag, \
         watched_tags.created_at AS _watched_tag_created_at \
         FROM movies m \
         LEFT JOIN user_data ud ON ud.user_id=? AND ud.item_id=CAST(m.id AS TEXT) \
         LEFT JOIN tags watched_tags ON watched_tags.movie_id=m.id AND watched_tags.tag='watched' \
         {where_sql} \
         ORDER BY COALESCE(ud.last_played_date, watched_tags.created_at, m.updated_at) DESC"
    );
    let mut bound = vec![Param::text(WEB_USER_ID)];
    bound.extend(params.iter().cloned());
    let columns = recent_columns();
    query_map(conn, &sql, &bound, |row| Row::read(row, &columns)).map_err(QueryError::from)
}

/// `database.py:494-499` — `_continue_progress_state`.
///
/// Returns `(position_seconds, completed)`. `completed` is an **OR** of three
/// signals: `played`, a `watched` tag, or progress at/over the threshold.
fn continue_progress_state(movie: &Row) -> (f64, bool) {
    let ticks = movie.integer("_playback_position_ticks").unwrap_or(0);
    #[allow(clippy::cast_precision_loss)]
    let position = ticks as f64 / TICKS_PER_SECOND as f64;
    let duration = duration_seconds_for_progress(movie.real("duration").unwrap_or(0.0), position);
    let completed_by_progress =
        duration > 0.0 && position > 0.0 && (position / duration) >= WATCHED_THRESHOLD;
    let played = movie.integer("_played").unwrap_or(0) != 0;
    let watched_tag = movie.integer("_watched_tag").unwrap_or(0) != 0;
    (position, played || watched_tag || completed_by_progress)
}

/// `database.py:502-503` — `_continue_activity_date`.
fn continue_activity_date(movie: &Row) -> String {
    movie
        .text("_last_played_date")
        .filter(|value| !value.is_empty())
        .or_else(|| {
            movie
                .text("_watched_tag_created_at")
                .filter(|value| !value.is_empty())
        })
        .unwrap_or("")
        .to_owned()
}

/// `database.py:506-518` — the episode number used for ordering.
fn episode_order_value(movie: &Row) -> Option<i64> {
    movie
        .integer("tmdb_episode")
        .or_else(|| movie.integer("episode_number"))
}

/// `database.py:516-518` — `(order is None, order or 0, path or "", id)`.
fn episode_sort_key(movie: &Row) -> (bool, i64, String, i64) {
    let order = episode_order_value(movie);
    (
        order.is_none(),
        order.unwrap_or(0),
        movie.text("path").unwrap_or("").to_owned(),
        movie.id().unwrap_or(0),
    )
}

/// Which rows belong to the same season (`database.py:521-533`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum SeasonKey {
    /// `tmdb_id` **and** `tmdb_season` are both present.
    Tmdb {
        media_root: String,
        tmdb_id: String,
        tmdb_season: String,
    },
    /// No tmdb season, but a non-empty `folder_levels`.
    Folder { media_root: String, folder: String },
    /// Neither: fall back to the parent directory of `path`.
    Path { media_root: String, parent: String },
}

/// `database.py:521-533` — `_season_group_key`.
///
/// Returns `None` when the row is not TV-like at all
/// (`tmdb_type != 'tv'` and no episode number), which keeps single films out of
/// the season machinery.
fn season_group_key(movie: &Row) -> Option<SeasonKey> {
    let is_tv = movie.text("tmdb_type") == Some("tv");
    if !is_tv && episode_order_value(movie).is_none() {
        return None;
    }
    let media_root = movie.text("media_root").unwrap_or("").to_owned();
    match (movie.integer("tmdb_id"), movie.integer("tmdb_season")) {
        (Some(tmdb_id), Some(tmdb_season)) => Some(SeasonKey::Tmdb {
            media_root,
            tmdb_id: tmdb_id.to_string(),
            tmdb_season: tmdb_season.to_string(),
        }),
        _ => {
            let folder = movie
                .text("folder_levels")
                .unwrap_or("")
                .trim_matches('/')
                .to_owned();
            if !folder.is_empty() {
                return Some(SeasonKey::Folder { media_root, folder });
            }
            let path = movie.text("path").unwrap_or("");
            if path.is_empty() {
                return None;
            }
            Some(SeasonKey::Path {
                media_root,
                parent: Path::new(path)
                    .parent()
                    .map(|parent| parent.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            })
        }
    }
}

/// `database.py:536-542` — `_add_continue_candidate`.
///
/// An existing candidate is only replaced when the new sort date is strictly
/// greater, so the first (highest) date wins.
fn add_continue_candidate(candidates: &mut HashMap<i64, Row>, mut movie: Row, sort_date: &str) {
    let id = movie.id().unwrap_or_default();
    let sort_key = if sort_date.is_empty() {
        movie
            .text("updated_at")
            .filter(|value| !value.is_empty())
            .or_else(|| movie.text("created_at"))
            .unwrap_or("")
            .to_owned()
    } else {
        sort_date.to_owned()
    };
    let replace = match candidates.get(&id) {
        None => true,
        Some(existing) => {
            let current = existing.text("_continue_sort_date").unwrap_or("");
            sort_key.as_str() > current
        }
    };
    if replace {
        movie.set("_continue_sort_date", Value::String(sort_key));
        candidates.insert(id, movie);
    }
}

/// `database.py:645-651` — the final sort key.
fn candidate_sort_key(movie: &Row) -> (String, String, i64) {
    (
        movie.text("_continue_sort_date").unwrap_or("").to_owned(),
        movie.text("updated_at").unwrap_or("").to_owned(),
        movie.id().unwrap_or(0),
    )
}

fn max_string(left: &str, right: &str) -> String {
    if left >= right {
        left.to_owned()
    } else {
        right.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(fields: Vec<(&str, Value)>) -> Row {
        Row::from_fields(fields)
    }

    #[test]
    fn sixty_seconds_is_not_enough_but_sixty_one_is() {
        let at_min = row(vec![
            (
                "_playback_position_ticks",
                Value::Int(60 * TICKS_PER_SECOND),
            ),
            ("duration", Value::Int(1200)),
            ("_played", Value::Int(0)),
            ("_watched_tag", Value::Int(0)),
            ("_last_played_date", Value::from("2024-01-01 00:00:00")),
            ("updated_at", Value::from("2024-01-01 00:00:00")),
            ("created_at", Value::from("2024-01-01 00:00:00")),
            ("id", Value::Int(1)),
        ]);
        let (_position, completed) = continue_progress_state(&at_min);
        assert!(!completed);
        // The `>` is in the candidate test, which uses `ticks > MIN_CONTINUE_TICKS`.
        assert!(!(at_min.integer("_playback_position_ticks").unwrap() > MIN_CONTINUE_TICKS));
        let over = Row::from_fields(vec![(
            "_playback_position_ticks",
            Value::Int(61 * TICKS_PER_SECOND),
        )]);
        assert!(over.integer("_playback_position_ticks").unwrap() > MIN_CONTINUE_TICKS);
    }

    #[test]
    fn completed_is_an_or_of_three_signals() {
        let played = row(vec![
            ("_playback_position_ticks", Value::Int(0)),
            ("_played", Value::Int(1)),
            ("_watched_tag", Value::Int(0)),
        ]);
        assert!(continue_progress_state(&played).1);

        let tagged = row(vec![
            ("_playback_position_ticks", Value::Int(0)),
            ("_played", Value::Int(0)),
            ("_watched_tag", Value::Int(1)),
        ]);
        assert!(continue_progress_state(&tagged).1);

        // Exactly 0.9 counts (`>=`).
        let exact = row(vec![
            (
                "_playback_position_ticks",
                Value::Int(1080 * TICKS_PER_SECOND),
            ),
            ("duration", Value::Int(1200)),
            ("_played", Value::Int(0)),
            ("_watched_tag", Value::Int(0)),
        ]);
        assert!(continue_progress_state(&exact).1);

        let below = row(vec![
            (
                "_playback_position_ticks",
                Value::Int(1079 * TICKS_PER_SECOND),
            ),
            ("duration", Value::Int(1200)),
            ("_played", Value::Int(0)),
            ("_watched_tag", Value::Int(0)),
        ]);
        assert!(!continue_progress_state(&below).1);
    }

    #[test]
    fn season_key_prefers_tmdb_then_folder_then_path() {
        let tmdb = row(vec![
            ("tmdb_type", Value::from("tv")),
            ("tmdb_id", Value::Int(200)),
            ("tmdb_season", Value::Int(1)),
            ("media_root", Value::from("/media/library")),
        ]);
        assert_eq!(
            season_group_key(&tmdb),
            Some(SeasonKey::Tmdb {
                media_root: "/media/library".to_owned(),
                tmdb_id: "200".to_owned(),
                tmdb_season: "1".to_owned()
            })
        );

        let folder = row(vec![
            ("episode_number", Value::Int(3)),
            ("media_root", Value::from("/media/library")),
            ("folder_levels", Value::from("Show/S01")),
        ]);
        assert_eq!(
            season_group_key(&folder),
            Some(SeasonKey::Folder {
                media_root: "/media/library".to_owned(),
                folder: "Show/S01".to_owned()
            })
        );

        let path = row(vec![
            ("episode_number", Value::Int(3)),
            ("media_root", Value::from("/media/library")),
            ("folder_levels", Value::from("")),
            ("path", Value::from("/media/library/PathShow/p1.mkv")),
        ]);
        assert_eq!(
            season_group_key(&path),
            Some(SeasonKey::Path {
                media_root: "/media/library".to_owned(),
                parent: "/media/library/PathShow".to_owned()
            })
        );

        // A plain film with no episode number has no season.
        let film = row(vec![("tmdb_type", Value::from("movie"))]);
        assert_eq!(season_group_key(&film), None);
    }

    #[test]
    fn episode_sort_key_puts_missing_episodes_last() {
        let first = row(vec![
            ("episode_number", Value::Int(1)),
            ("path", Value::from("a")),
            ("id", Value::Int(1)),
        ]);
        let none = row(vec![("path", Value::from("a")), ("id", Value::Int(2))]);
        assert!(episode_sort_key(&first) < episode_sort_key(&none));
    }
}
