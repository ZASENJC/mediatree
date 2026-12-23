//! `get_movies`, `search_movies` and the two decorations every list response
//! goes through (`database.py:282-367`, `:370-395`, `:468-484`, `:686-725`).
//!
//! All three list endpoints (`/api/movies`, `/api/favorites`, `/api/search`) and
//! `get_folder_specials` return the same `{"movies": [...], "total": n}` shape
//! built from [`MOVIE_RESPONSE_COLUMNS`](crate::sql::MOVIE_RESPONSE_COLUMNS) plus
//! `tags`, `playback_position`, `progress_percent` and (when the row has an
//! episode number) `episode_label`. That is 39 keys, verified against
//! `movies_default.json` by the integration tests.

use rusqlite::Connection;

use crate::pyjson::Value;
use crate::queries::{
    placeholders, query_map, query_scalar, Param, QueryError, CONTENT_ROLE_SPECIAL,
    TICKS_PER_SECOND, WEB_USER_ID,
};
use crate::row::{Column, Row};
use crate::sql::{
    below, decode_json_list, duration_seconds_for_progress, episode_label, escape_like,
    python_round_to_i64, IN_FOLDER, IN_LIBRARY_ROOT, MAIN_CONTENT_WHERE, MOVIE_RESPONSE_COLUMNS,
};

/// The 35 columns of [`MOVIE_RESPONSE_COLUMNS`], in `SELECT` order.
///
/// Kept in the same order as the SQL text so [`Row::read`] can read positionally;
/// `row::read_all` is *not* used here because the list responses deliberately
/// omit the 15 columns that only the detail response carries.
pub(crate) const MOVIE_COLUMNS: &[Column] = &[
    Column::integer("id"),
    Column::text("path"),
    Column::text("code"),
    Column::text("title"),
    Column::text("original_title"),
    Column::text("overview"),
    Column::text("actress"),
    Column::text("release_date"),
    Column::integer("duration"),
    Column::text("cover_local"),
    Column::text("cover_remote"),
    Column::dynamic("javdb_score"),
    Column::integer("javdb_likes"),
    Column::text("folder_levels"),
    Column::text("created_at"),
    Column::text("updated_at"),
    Column::text("media_root"),
    Column::integer("tmdb_id"),
    Column::text("tmdb_type"),
    Column::integer("tmdb_season"),
    Column::integer("tmdb_episode"),
    Column::text("episode_title"),
    Column::text("episode_overview"),
    Column::text("episode_still"),
    Column::text("episode_still_local"),
    Column::text("clean_title"),
    Column::integer("episode_number"),
    Column::text("display_title"),
    Column::text("external_audio_tracks"),
    Column::text("genre"),
    Column::text("content_rating"),
    Column::text("cast"),
    Column::text("crew"),
    Column::text("content_role"),
    Column::text("special_parent_levels"),
];

/// The same 35 columns for the `get_recent_watched` join, where every name is
/// aliased `m.` in SQL but comes back unprefixed.
pub(crate) fn movie_columns_m() -> &'static [Column] {
    MOVIE_COLUMNS
}

/// The 35 columns as a slice, for callers outside this module.
pub(crate) fn movie_columns() -> &'static [Column] {
    MOVIE_COLUMNS
}

/// One page of movies plus the unpaged `total`.
#[derive(Debug, Clone, PartialEq)]
pub struct MoviePage {
    /// The page's rows, decorated like Python's.
    pub movies: Vec<Row>,
    /// `COUNT(*)` over the same `WHERE`, computed before `LIMIT`/`OFFSET`.
    pub total: i64,
}

impl MoviePage {
    /// The page as the `{"movies": [...], "total": n}` response.
    #[must_use]
    pub fn to_value(&self) -> Value {
        Value::object([
            (
                "movies",
                Value::Array(self.movies.iter().map(Row::to_value).collect()),
            ),
            ("total", Value::Int(self.total)),
        ])
    }
}

/// Everything `get_movies` accepts (`database.py:282-284`), with Python's
/// defaults.
#[derive(Debug, Clone, PartialEq)]
pub struct MovieQuery {
    /// `folder` — exact match **or** descendant prefix match.
    pub folder: String,
    /// Only movies that lie directly in the root of one of these libraries, or of any
    /// library when there are none (DIFF-122).
    pub loose_in: Option<Vec<String>>,
    /// `tag` — a `tags.tag` value such as `"favorite"`.
    pub tag: String,
    /// `code` — `%LIKE%`.
    pub code: String,
    /// `actress` — `%LIKE%`.
    pub actress: String,
    /// `staff` — `%LIKE%` against `actress`, `"cast"` **or** `crew`.
    pub staff: String,
    /// `media_root` — exact match.
    pub media_root: String,
    /// `category_id` — 0 means "no filter"; a missing or empty category also
    /// means "no filter" (DIFF-025).
    pub category_id: i64,
    /// `limit` — bound straight into SQL, so a negative value is SQLite's
    /// "unlimited" (DIFF-024).
    pub limit: i64,
    /// `offset` — bound straight into SQL, so a negative value is 0.
    pub offset: i64,
    /// One of `created_desc`, `created_asc`, `release_date_desc`,
    /// `release_date_asc`, `name`, `random`; anything else falls back to
    /// `created_desc`.
    pub sort: String,
}

impl Default for MovieQuery {
    fn default() -> Self {
        Self {
            folder: String::new(),
            loose_in: None,
            tag: String::new(),
            code: String::new(),
            actress: String::new(),
            staff: String::new(),
            media_root: String::new(),
            category_id: 0,
            limit: 50,
            offset: 0,
            sort: "created_desc".to_owned(),
        }
    }
}

/// `database.py:326-329` — the episode ordering used by `name` sort and by the
/// `folder` + `created_desc` override.
///
/// Episodes come first in numeric order, and rows **without** an episode number
/// sort last: `CASE WHEN COALESCE(tmdb_episode, episode_number) IS NULL THEN 1
/// ELSE 0 END` ascending.
const EPISODE_ORDER: &str =
    "CASE WHEN COALESCE(tmdb_episode, episode_number) IS NULL THEN 1 ELSE 0 END, \
COALESCE(tmdb_episode, episode_number) ASC";

/// `database.py:330-337` — the `sort` → `ORDER BY` map, with `database.py:338`'s
/// silent fallback for an unknown value.
fn order_by(sort: &str, folder: &str) -> String {
    let order = match sort {
        "created_asc" => "ORDER BY created_at ASC",
        "release_date_desc" => "ORDER BY release_date DESC",
        "release_date_asc" => "ORDER BY release_date ASC",
        "name" => {
            return format!(
            "ORDER BY COALESCE(clean_title, title, code) ASC, {EPISODE_ORDER}, folder_levels ASC"
        )
        }
        "random" => "ORDER BY RANDOM()",
        // `created_desc` and every unrecognised value.
        _ => "ORDER BY created_at DESC",
    };
    // `database.py:339-340`: browsing one folder with the default sort puts
    // episodes in order instead of interleaving them by creation date.
    if !folder.is_empty() && sort == "created_desc" {
        return format!("ORDER BY {EPISODE_ORDER}, created_at DESC");
    }
    order.to_owned()
}

/// Builds the shared `WHERE` clause and its parameters (`database.py:286-319`).
///
/// The `category_id` branch is the surprising one: a category that exists but
/// holds no ids adds **no** condition at all, so the filter silently disappears
/// (DIFF-025, reproduced deliberately).
fn build_where(conn: &Connection, query: &MovieQuery) -> Result<(String, Vec<Param>), QueryError> {
    let mut where_sql = format!(" WHERE {MAIN_CONTENT_WHERE}");
    let mut params = Vec::new();
    if !query.tag.is_empty() {
        where_sql.push_str(" AND id IN (SELECT movie_id FROM tags WHERE tag = ?)");
        params.push(Param::text(&query.tag));
    }
    if !query.folder.is_empty() {
        where_sql.push_str(&format!(" AND {IN_FOLDER}"));
        params.push(Param::text(&query.folder));
        params.extend(below(&query.folder).map(Param::text));
    }
    if let Some(libraries) = &query.loose_in {
        where_sql.push_str(&format!(" AND {IN_LIBRARY_ROOT}"));
        if !libraries.is_empty() {
            where_sql.push_str(&format!(
                " AND media_root IN ({})",
                placeholders(libraries.len())
            ));
            params.extend(libraries.iter().map(Param::text));
        }
    }
    if !query.code.is_empty() {
        where_sql.push_str(" AND code LIKE ? ESCAPE '\\'");
        params.push(Param::text(format!("%{}%", escape_like(&query.code))));
    }
    if !query.actress.is_empty() {
        where_sql.push_str(" AND actress LIKE ? ESCAPE '\\'");
        params.push(Param::text(format!("%{}%", escape_like(&query.actress))));
    }
    if !query.staff.is_empty() {
        where_sql.push_str(
            " AND (actress LIKE ? ESCAPE '\\' OR \"cast\" LIKE ? ESCAPE '\\' OR crew LIKE ? ESCAPE '\\')",
        );
        let like = format!("%{}%", escape_like(&query.staff));
        params.push(Param::text(&like));
        params.push(Param::text(&like));
        params.push(Param::text(&like));
    }
    if !query.media_root.is_empty() {
        where_sql.push_str(" AND media_root = ?");
        params.push(Param::text(&query.media_root));
    }
    if query.category_id != 0 {
        let ids = category_movie_ids(conn, query.category_id)?;
        if !ids.is_empty() {
            where_sql.push_str(&format!(" AND id IN ({})", placeholders(ids.len())));
            for id in ids {
                params.push(Param::Int(id));
            }
        }
    }
    Ok((where_sql, params))
}

/// `database.py:312-315` — reads `categories.movie_ids` for the filter.
///
/// Python calls `json.loads` here **without** a `try`, so a malformed
/// `movie_ids` raises and the request fails with a 500. Preserved: this is the
/// one JSON column whose damage is not swallowed (B6 §5).
fn category_movie_ids(conn: &Connection, category_id: i64) -> Result<Vec<i64>, QueryError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT movie_ids FROM categories WHERE id=?",
            [category_id],
            |row| row.get(0),
        )
        .or_else(|error| match error {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other),
        })?;
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    match crate::pyjson_parse::parse_json(&raw) {
        Ok(Value::Array(items)) => Ok(items.iter().filter_map(Value::as_i64).collect()),
        Ok(_) => Err(QueryError::InvalidJson {
            column: "categories.movie_ids",
        }),
        Err(_) => Err(QueryError::InvalidJson {
            column: "categories.movie_ids",
        }),
    }
}

/// `database.py:282-367` — `get_movies`.
///
/// # Errors
///
/// Propagates SQLite failures; a malformed `categories.movie_ids` is
/// [`QueryError::InvalidJson`] because Python lets `json.loads` raise there.
pub fn get_movies(conn: &Connection, query: &MovieQuery) -> Result<MoviePage, QueryError> {
    let (where_sql, params) = build_where(conn, query)?;

    let count_sql = format!("SELECT COUNT(*) FROM movies{where_sql}");
    let total: i64 = query_scalar(conn, &count_sql, &params)?;

    let order = order_by(&query.sort, &query.folder);
    // Files of one scan often share `created_at`; Python lists those in id order.
    let sql = format!(
        "SELECT {MOVIE_RESPONSE_COLUMNS} FROM movies{where_sql} {order}, id LIMIT ? OFFSET ?"
    );
    let mut page_params = params;
    page_params.push(Param::Int(query.limit));
    page_params.push(Param::Int(query.offset));

    let mut movies = query_map(conn, &sql, &page_params, |row| {
        Row::read(row, MOVIE_COLUMNS)
    })?;
    decorate_local_episode_fields(&mut movies);
    attach_tags_and_progress(conn, &mut movies)?;
    Ok(MoviePage { movies, total })
}

/// `database.py:686-725` — `search_movies`.
///
/// Note the function-level semantics differ from the route's: an empty `q`
/// matches everything here, while `/api/search` short-circuits to an empty page
/// before calling this (DIFF-026). The Rust port keeps both behaviours; the
/// module layer is responsible for the early return.
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn search_movies(
    conn: &Connection,
    q: &str,
    media_root: &str,
    limit: i64,
    offset: i64,
    field: &str,
) -> Result<MoviePage, QueryError> {
    let like = format!("%{}%", escape_like(q));
    let mut where_sql = if field == "staff" {
        format!(
            " WHERE {MAIN_CONTENT_WHERE} AND (actress LIKE ? ESCAPE '\\' OR \"cast\" LIKE ? ESCAPE '\\' OR crew LIKE ? ESCAPE '\\')"
        )
    } else {
        format!(
            " WHERE {MAIN_CONTENT_WHERE} AND (code LIKE ? ESCAPE '\\' OR title LIKE ? ESCAPE '\\' OR clean_title LIKE ? ESCAPE '\\' OR display_title LIKE ? ESCAPE '\\' OR actress LIKE ? ESCAPE '\\')"
        )
    };
    let bind_count = if field == "staff" { 3 } else { 5 };
    let mut params: Vec<Param> = (0..bind_count).map(|_| Param::text(&like)).collect();
    if !media_root.is_empty() {
        where_sql.push_str(" AND media_root = ?");
        params.push(Param::text(media_root));
    }

    let count_sql = format!("SELECT COUNT(*) FROM movies{where_sql}");
    let total: i64 = query_scalar(conn, &count_sql, &params)?;

    let sql = format!(
        "SELECT {MOVIE_RESPONSE_COLUMNS} FROM movies{where_sql} ORDER BY updated_at DESC LIMIT ? OFFSET ?"
    );
    let mut page_params = params;
    page_params.push(Param::Int(limit));
    page_params.push(Param::Int(offset));
    let mut movies = query_map(conn, &sql, &page_params, |row| {
        Row::read(row, MOVIE_COLUMNS)
    })?;
    decorate_local_episode_fields(&mut movies);
    attach_tags_and_progress(conn, &mut movies)?;
    Ok(MoviePage { movies, total })
}

/// `database.py:468-484` — `_decorate_local_episode_fields`.
///
/// Four effects, in order:
///
/// 1. `external_audio_tracks` TEXT is decoded into a JSON array;
/// 2. `episode_label` is **added** (not set to null) when the row has an episode
///    number — hence 39 keys instead of 38 for movies without one;
/// 3. an empty `display_title` is rebuilt as `"<base> - <label>"` (or just the
///    base when there is no label);
/// 4. a missing `title` falls back to the stripped `clean_title`.
pub fn decorate_local_episode_fields(movies: &mut [Row]) {
    for movie in movies.iter_mut() {
        let tracks = decode_json_list(movie.get("external_audio_tracks"));
        movie.set("external_audio_tracks", Value::Array(tracks));

        let episode = movie
            .integer("tmdb_episode")
            .or_else(|| movie.integer("episode_number"));
        let label = episode_label(episode);
        let clean_title = movie
            .text("clean_title")
            .map(str::trim)
            .unwrap_or("")
            .to_owned();
        if !label.is_empty() {
            movie.set("episode_label", Value::String(label.clone()));
        }

        let needs_display_title = matches!(movie.get("display_title"), None | Some(Value::Null))
            || movie.text("display_title").is_some_and(str::is_empty);
        if needs_display_title {
            let base = if !clean_title.is_empty() {
                clean_title.clone()
            } else {
                movie
                    .text("title")
                    .filter(|text| !text.is_empty())
                    .or_else(|| movie.text("code"))
                    .unwrap_or("")
                    .to_owned()
            };
            let display = if !base.is_empty() && !label.is_empty() {
                format!("{base} - {label}")
            } else {
                base
            };
            movie.set("display_title", Value::String(display));
        }
        let has_title = movie.text("title").is_some_and(|text| !text.is_empty());
        if !clean_title.is_empty() && !has_title {
            movie.set("title", Value::String(clean_title));
        }
    }
}

/// `database.py:420-465` — `_decorate_special_movie_fields`.
///
/// A special (extra/bonus) row never has scraped metadata, so the detail and
/// specials responses replace its titles with the **file** title and blank every
/// scraped field. Keys that are not selected (`scraper_raw` in a list response)
/// are left alone, which is why this checks [`Row::contains`] instead of blindly
/// overwriting.
pub fn decorate_special_movie_fields(movies: &mut [Row]) {
    for movie in movies.iter_mut() {
        // Python: `(m.get("content_role") or CONTENT_ROLE_MAIN) != CONTENT_ROLE_SPECIAL`.
        let role = movie
            .text("content_role")
            .filter(|value| !value.is_empty())
            .unwrap_or(crate::queries::CONTENT_ROLE_MAIN);
        if role != CONTENT_ROLE_SPECIAL {
            continue;
        }
        let file_title = first_non_empty([
            crate::sql::file_title_from_path(movie.text("path")),
            movie.text("display_title").unwrap_or("").to_owned(),
            movie.text("title").unwrap_or("").to_owned(),
            movie.text("clean_title").unwrap_or("").to_owned(),
            movie.text("code").unwrap_or("").to_owned(),
        ]);
        for key in ["code", "title", "clean_title", "display_title"] {
            movie.set(key, Value::String(file_title.clone()));
        }
        for key in [
            "original_title",
            "overview",
            "actress",
            "release_date",
            "javdb_score",
            "javdb_likes",
            "tmdb_id",
            "tmdb_type",
            "tmdb_season",
            "tmdb_episode",
            "episode_title",
            "episode_overview",
            "episode_still",
            "episode_still_local",
            "episode_number",
            "genre",
            "content_rating",
        ] {
            movie.set(key, Value::Null);
        }
        movie.set("cast", Value::Array(Vec::new()));
        movie.set("crew", Value::Array(Vec::new()));
        for key in [
            "scraper_source",
            "source_id",
            "bangumi_id",
            "javdb_id",
            "scraper_raw",
            "review_candidates",
            "keywords",
            "studios",
            "tagline",
            "status",
        ] {
            if movie.contains(key) {
                movie.set(key, Value::Null);
            }
        }
        if movie.contains("pending_review") {
            movie.set("pending_review", Value::Int(0));
        }
    }
}

fn first_non_empty<const N: usize>(candidates: [String; N]) -> String {
    candidates
        .into_iter()
        .find(|candidate| !candidate.is_empty())
        .unwrap_or_default()
}

/// `database.py:988-1006` — attaches `tags` and then the progress fields.
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn attach_tags_and_progress(conn: &Connection, movies: &mut [Row]) -> Result<(), QueryError> {
    attach_tags(conn, movies)?;
    attach_progress(conn, movies)
}

/// `database.py:353-365` — fills `tags` with every `tags.tag` value per movie.
///
/// No `ORDER BY`: Python's order is the table's physical order (DIFF-029), and
/// the golden compares the array as a set. Reproduced as-is rather than sorted.
fn attach_tags(conn: &Connection, movies: &mut [Row]) -> Result<(), QueryError> {
    if movies.is_empty() {
        return Ok(());
    }
    let ids: Vec<i64> = movies.iter().filter_map(Row::id).collect();
    if ids.is_empty() {
        return Ok(());
    }
    let sql = format!(
        "SELECT movie_id, tag FROM tags WHERE movie_id IN ({})",
        placeholders(ids.len())
    );
    let params: Vec<Param> = ids.iter().copied().map(Param::Int).collect();
    let mut tag_map: std::collections::HashMap<i64, Vec<String>> = std::collections::HashMap::new();
    for (movie_id, tag) in query_map(conn, &sql, &params, |row| {
        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
    })? {
        tag_map.entry(movie_id).or_default().push(tag);
    }
    for movie in movies.iter_mut() {
        let tags = movie
            .id()
            .and_then(|id| tag_map.get(&id).cloned())
            .unwrap_or_default();
        movie.set(
            "tags",
            Value::Array(tags.into_iter().map(Value::String).collect()),
        );
    }
    Ok(())
}

/// `database.py:370-395` — `_attach_progress`.
///
/// Adds `playback_position` (seconds as a float) and `progress_percent` (an
/// integer, 0..=100), and re-adds `"watched"` to `tags` whenever
/// `user_data.played = 1` — that last part is why deleting the `watched` tag
/// does not actually un-watch a movie (DIFF-018).
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn attach_progress(conn: &Connection, movies: &mut [Row]) -> Result<(), QueryError> {
    if movies.is_empty() {
        return Ok(());
    }
    let ids: Vec<String> = movies
        .iter()
        .filter_map(Row::id)
        .map(|id| id.to_string())
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let sql = format!(
        "SELECT item_id, playback_position_ticks, played FROM user_data WHERE user_id=? AND item_id IN ({})",
        placeholders(ids.len())
    );
    let mut params = vec![Param::text(WEB_USER_ID)];
    params.extend(ids.iter().map(|id| Param::text(id.clone())));
    let mut progress: std::collections::HashMap<String, (i64, bool)> =
        std::collections::HashMap::new();
    for (item_id, ticks, played) in query_map(conn, &sql, &params, |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)? != 0,
        ))
    })? {
        progress.insert(item_id, (ticks, played));
    }

    for movie in movies.iter_mut() {
        let key = movie.id().map(|id| id.to_string()).unwrap_or_default();
        let (ticks, played) = progress.get(&key).copied().unwrap_or((0, false));
        #[allow(clippy::cast_precision_loss)]
        let position_seconds = ticks as f64 / TICKS_PER_SECOND as f64;
        let duration = movie.real("duration").unwrap_or(0.0);
        let duration = duration_seconds_for_progress(duration, position_seconds);
        let mut percent = 0_i64;
        if duration > 0.0 && position_seconds > 0.0 {
            let raw = python_round_to_i64((position_seconds / duration) * 100.0);
            percent = raw.clamp(0, 100);
        }
        movie.set("playback_position", Value::Float(position_seconds));
        movie.set("progress_percent", Value::Int(percent));
        if played {
            let already = matches!(
                movie.get("tags"),
                Some(Value::Array(items))
                    if items.iter().any(|item| item.as_str() == Some("watched"))
            );
            if !already {
                if let Some(Value::Array(items)) = movie.get("tags").cloned() {
                    let mut items = items;
                    items.push(Value::String("watched".to_owned()));
                    movie.set("tags", Value::Array(items));
                } else {
                    movie.set(
                        "tags",
                        Value::Array(vec![Value::String("watched".to_owned())]),
                    );
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_by_falls_back_to_created_desc() {
        assert_eq!(order_by("created_desc", ""), "ORDER BY created_at DESC");
        assert_eq!(order_by("not_a_sort", ""), "ORDER BY created_at DESC");
        assert_eq!(order_by("", ""), "ORDER BY created_at DESC");
        assert_eq!(order_by("created_asc", ""), "ORDER BY created_at ASC");
        assert_eq!(
            order_by("release_date_asc", ""),
            "ORDER BY release_date ASC"
        );
    }

    #[test]
    fn folder_browsing_overrides_created_desc_only() {
        let ordered = order_by("created_desc", "Show");
        assert!(ordered.starts_with("ORDER BY CASE WHEN COALESCE(tmdb_episode"));
        assert!(ordered.ends_with("created_at DESC"));
        // Any other sort keeps its own ordering.
        assert_eq!(order_by("created_asc", "Show"), "ORDER BY created_at ASC");
        assert_eq!(
            order_by("name", "Show"),
            format!("ORDER BY COALESCE(clean_title, title, code) ASC, {EPISODE_ORDER}, folder_levels ASC")
        );
    }

    #[test]
    fn movie_columns_line_up_with_the_sql_list() {
        // The SQL lists 35 names; `Row::read` is positional, so a mismatch would
        // silently shift every later value.
        let names: Vec<&str> = MOVIE_RESPONSE_COLUMNS
            .split(',')
            .map(|part| part.trim().trim_matches('"'))
            .collect();
        let columns: Vec<&str> = MOVIE_COLUMNS.iter().map(|column| column.name).collect();
        assert_eq!(names, columns);
    }

    #[test]
    fn special_decoration_needs_a_special_role() {
        let mut rows = vec![Row::from_fields([
            ("content_role", Value::from("main")),
            ("code", Value::from("KEEP")),
        ])];
        decorate_special_movie_fields(&mut rows);
        assert_eq!(rows[0].text("code"), Some("KEEP"));
    }

    #[test]
    fn special_decoration_uses_the_file_title() {
        let mut rows = vec![Row::from_fields([
            ("content_role", Value::from("special")),
            ("path", Value::from("/media/x/Show/sp/making-of.mkv")),
            ("code", Value::from("OLD")),
            ("title", Value::from("Old Title")),
            ("display_title", Value::from("Old Display")),
            ("clean_title", Value::from("Old Clean")),
            ("cast", Value::from("[]")),
            ("crew", Value::from("[]")),
        ])];
        decorate_special_movie_fields(&mut rows);
        let row = &rows[0];
        assert_eq!(row.text("code"), Some("making-of"));
        assert_eq!(row.text("title"), Some("making-of"));
        assert_eq!(row.text("display_title"), Some("making-of"));
        assert_eq!(row.text("clean_title"), Some("making-of"));
        assert_eq!(row.get("cast"), Some(&Value::Array(Vec::new())));
        assert_eq!(row.get("episode_number"), Some(&Value::Null));
    }
}
