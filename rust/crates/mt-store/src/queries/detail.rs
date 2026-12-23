//! `get_movie_detail`, `get_folder_specials` and `get_progress`
//! (`database.py:1023-1053`, `:1056-1123`, `:1374-1391`).
//!
//! `get_movie_detail` is the only response whose **key set is dynamic** (DIFF-027,
//! pending): it starts from `SELECT *` (50 columns) and then `javdb_cache`
//! backfill can add `director`, `studio`, `javdb_comments`, `series`, `dvd_id`
//! and friends when the column is missing in the table. `detail_alpha.json` has
//! 56 keys, `detail_special.json` 52 — so the row here is a [`Row`], never a
//! fixed struct.

use rusqlite::Connection;

use crate::pyjson::Value;
use crate::queries::movies::{attach_tags_and_progress, decorate_local_episode_fields};
use crate::queries::row_helpers::attach_progress_single;
use crate::queries::{
    query_map, query_scalar, Param, QueryError, CONTENT_ROLE_SPECIAL, WEB_USER_ID,
};
use crate::row::Row;
use crate::sql::{duration_seconds_for_progress, MOVIE_RESPONSE_COLUMNS};

/// `database.py:1023-1053` — `get_folder_specials`.
///
/// `show_specials` comes from `folder_special_settings`; when it is off the
/// `movies` array is empty **but `special_count` is still returned**, which is
/// what lets the UI show a "3 specials" badge on a collapsed folder.
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn get_folder_specials(
    conn: &Connection,
    folder_levels: &str,
    media_root: &str,
    include_movies: bool,
) -> Result<FolderSpecials, QueryError> {
    let show_specials: bool = conn
        .query_row(
            "SELECT show_specials FROM folder_special_settings WHERE media_root=? AND folder_levels=?",
            [media_root, folder_levels],
            |row| row.get::<_, i64>(0),
        )
        .map(|value| value != 0)
        .or_else(|error| match error {
            rusqlite::Error::QueryReturnedNoRows => Ok(false),
            other => Err(other),
        })?;

    let where_sql = "WHERE media_root=? AND COALESCE(content_role, 'main') = 'special' \
         AND (special_parent_levels=? \
              OR (special_parent_levels>=? AND special_parent_levels<?))";
    let [lower, upper] = crate::sql::below(folder_levels);
    let params = [media_root, folder_levels, &lower, &upper].map(Param::text);
    let special_count: i64 = query_scalar(
        conn,
        &format!("SELECT COUNT(*) FROM movies {where_sql}"),
        &params,
    )?;

    let mut movies = Vec::new();
    if (show_specials || include_movies) && special_count != 0 {
        let sql = format!(
            "SELECT {MOVIE_RESPONSE_COLUMNS} FROM movies {where_sql} \
             ORDER BY folder_levels ASC, COALESCE(clean_title, title, code) ASC, path ASC"
        );
        let columns = crate::queries::movies::movie_columns();
        movies = query_map(conn, &sql, &params, |row| Row::read(row, columns))?;
        crate::queries::movies::decorate_special_movie_fields(&mut movies);
        decorate_local_episode_fields(&mut movies);
        attach_tags_and_progress(conn, &mut movies)?;
    }
    Ok(FolderSpecials {
        show_specials,
        special_count,
        movies,
    })
}

/// Response of `get_folder_specials`.
#[derive(Debug, Clone, PartialEq)]
pub struct FolderSpecials {
    /// Whether the folder's specials are visible.
    pub show_specials: bool,
    /// How many special rows the folder (and its descendants) holds.
    pub special_count: i64,
    /// The special rows, empty unless `show_specials` or `include_movies`.
    pub movies: Vec<Row>,
}

impl FolderSpecials {
    /// The response object.
    #[must_use]
    pub fn to_value(&self) -> Value {
        Value::object([
            ("show_specials", Value::Bool(self.show_specials)),
            ("special_count", Value::Int(self.special_count)),
            (
                "movies",
                Value::Array(self.movies.iter().map(Row::to_value).collect()),
            ),
        ])
    }
}

/// `database.py:1056-1123` — `get_movie_detail`.
///
/// Returns `None` for a missing id; the route turns that into a 404 with
/// `{"detail": "Movie not found"}`.
///
/// Seven steps, in Python's order (steps 3-7 all mutate the same dict, so order
/// decides which value survives):
///
/// 1. `SELECT *` — all 50 columns;
/// 2. special-set field scrubbing;
/// 3. local episode fields (audio tracks decoded, `episode_label` added);
/// 4. `tags` — **no `ORDER BY`** (DIFF-029);
/// 5. `cast`/`crew` JSON decode with the legacy comma-split fallback;
/// 6. `_attach_progress`, which also re-adds the `watched` tag when `played = 1`;
/// 7. `javdb_thumbnails` / `scraper_raw` decode, then `javdb_cache` backfill.
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn get_movie_detail(conn: &Connection, movie_id: i64) -> Result<Option<Row>, QueryError> {
    let mut statement = conn.prepare("SELECT * FROM movies WHERE id=?")?;
    let mut rows = statement.query([movie_id])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let mut movie = Row::read_all(row)?;
    drop(rows);
    drop(statement);

    crate::queries::movies::decorate_special_movie_fields(std::slice::from_mut(&mut movie));
    decorate_local_episode_fields(std::slice::from_mut(&mut movie));

    // Step 4: tags, in table order.
    let tags = query_map(
        conn,
        "SELECT tag FROM tags WHERE movie_id=?",
        &[Param::Int(movie_id)],
        |row| row.get::<_, String>(0),
    )?;
    movie.set(
        "tags",
        Value::Array(tags.into_iter().map(Value::String).collect()),
    );

    // Step 5: cast/crew.
    for key in ["cast", "crew"] {
        let value = match movie.get(key) {
            Some(Value::String(raw)) => {
                if raw.is_empty() {
                    Value::Array(Vec::new())
                } else {
                    match crate::pyjson_parse::parse_json(raw) {
                        Ok(parsed) => parsed,
                        Err(_) => legacy_cast_list(raw),
                    }
                }
            }
            Some(Value::Array(_)) => movie.get(key).cloned().unwrap_or(Value::Null),
            _ => Value::Array(Vec::new()),
        };
        movie.set(key, value);
    }

    // Step 6: progress (adds `watched` to `tags` when played).
    attach_progress_single(conn, &mut movie)?;

    // Step 7a: the two JSON TEXT columns.
    if let Some(Value::String(raw)) = movie.get("javdb_thumbnails").cloned() {
        if !raw.is_empty() {
            if let Ok(parsed) = crate::pyjson_parse::parse_json(&raw) {
                movie.set("javdb_thumbnails", parsed);
            } else {
                movie.set("javdb_thumbnails", Value::Array(Vec::new()));
            }
        }
    }
    if let Some(Value::String(raw)) = movie.get("scraper_raw").cloned() {
        if !raw.is_empty() {
            if let Ok(parsed) = crate::pyjson_parse::parse_json(&raw) {
                movie.set("scraper_raw", parsed);
            }
            // Python leaves the raw string alone when it is not valid JSON.
        }
    }

    // Step 7b.
    fill_from_javdb_cache(conn, &mut movie)?;
    Ok(Some(movie))
}

/// Completes a movie from the `javdb_cache` row of its code.
pub(super) fn fill_from_javdb_cache(conn: &Connection, movie: &mut Row) -> Result<(), QueryError> {
    let code = movie.text("code").unwrap_or("").to_owned();
    if !code.is_empty() {
        if let Some(cached) = load_javdb_cache(conn, &code)? {
            backfill_from_cache(movie, &cached);
        }
    }
    Ok(())
}

fn legacy_cast_list(raw: &str) -> Value {
    let items = raw
        .split(',')
        .filter(|part| !part.trim().is_empty())
        .map(|part| {
            Value::object([
                ("name", Value::from(part.trim())),
                ("source", Value::from("legacy")),
            ])
        })
        .collect();
    Value::Array(items)
}

fn load_javdb_cache(conn: &Connection, code: &str) -> Result<Option<Value>, QueryError> {
    let raw: Option<String> = conn
        .query_row("SELECT data FROM javdb_cache WHERE code=?", [code], |row| {
            row.get(0)
        })
        .or_else(|error| match error {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other),
        })?;
    let Some(raw) = raw else {
        return Ok(None);
    };
    // `except (json.JSONDecodeError, TypeError): pass` — a broken cache row is
    // silently ignored (`database.py:1121-1122`).
    Ok(crate::pyjson_parse::parse_json(&raw).ok())
}

/// `database.py:1091-1120` — the `javdb_cache` backfill.
///
/// Only fills fields that are **empty in the table**, and appends `Director` /
/// `Studio` crew entries only when they are not already there. The keys it can
/// introduce (`director`, `studio`, `series`, `dvd_id`, `javdb_comments`) are
/// why the detail response has no fixed key set (DIFF-027).
fn backfill_from_cache(movie: &mut Row, cached: &Value) {
    let Some(cache) = cache_object(cached) else {
        return;
    };
    let lookup = |key: &str| {
        cache
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    };

    let comments: Vec<String> = match lookup("javdb_comments") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        Some(Value::String(text)) => vec![text.clone()],
        _ => Vec::new(),
    };
    let overview = lookup("overview")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .or_else(|| comments.iter().find(|text| !text.is_empty()).cloned());

    for key in [
        "director",
        "series",
        "studio",
        "genre",
        "dvd_id",
        "javdb_score",
        "javdb_likes",
        "javdb_comments",
        "title",
        "original_title",
        "actress",
        "release_date",
        "duration",
        "cover_remote",
    ] {
        // `cached.get(key) is not None and not movie.get(key)`
        if let Some(value) = lookup(key) {
            if *value != Value::Null && is_falsy(movie.get(key)) {
                movie.set(key, value.clone());
            }
        }
    }
    if let Some(overview) = overview {
        if is_falsy(movie.get("overview")) {
            movie.set("overview", Value::String(overview));
        }
    }
    if let Some(thumbnails) = lookup("javdb_thumbnails") {
        if !is_falsy(Some(thumbnails)) && is_falsy(movie.get("javdb_thumbnails")) {
            if let Value::String(raw) = thumbnails {
                if let Ok(parsed) = crate::pyjson_parse::parse_json(raw) {
                    movie.set("javdb_thumbnails", parsed);
                }
            }
        }
    }
    if let Some(actress) = lookup("actress").and_then(Value::as_str) {
        if is_falsy(movie.get("cast")) {
            movie.set("cast", javdb_cast(actress));
        }
    }
    for (key, job) in [("director", "Director"), ("studio", "Studio")] {
        let Some(name) = lookup(key).and_then(Value::as_str) else {
            continue;
        };
        let already = match movie.get("crew") {
            Some(Value::Array(items)) => items.iter().any(|item| {
                matches!(item, Value::Object(_)) && crew_job(item).as_deref() == Some(job)
            }),
            _ => false,
        };
        if already {
            continue;
        }
        let mut crew = match movie.get("crew").cloned() {
            Some(Value::Array(items)) => items,
            _ => Vec::new(),
        };
        crew.push(Value::object([
            ("name", Value::from(name)),
            ("job", Value::from(job)),
            ("source", Value::from("javdb")),
        ]));
        movie.set("crew", Value::Array(crew));
    }
}

fn cache_object(cached: &Value) -> Option<Vec<(String, Value)>> {
    match cached {
        Value::Object(pairs) => Some(pairs.clone()),
        _ => None,
    }
}

fn crew_job(item: &Value) -> Option<String> {
    let Value::Object(pairs) = item else {
        return None;
    };
    pairs
        .iter()
        .find(|(name, _)| name == "job")
        .and_then(|(_, value)| value.as_str())
        .map(str::to_owned)
}

fn javdb_cast(actress: &str) -> Value {
    // Python: `.replace("，", ",").replace("、", ",")` — same result, one pass.
    let normalised = actress.replace(['，', '、'], ",");
    Value::Array(
        normalised
            .split(',')
            .filter(|name| !name.trim().is_empty())
            .map(|name| {
                Value::object([
                    ("name", Value::from(name.trim())),
                    ("role", Value::from("")),
                    ("source", Value::from("javdb")),
                ])
            })
            .collect(),
    )
}

/// Python truthiness for the values a `sqlite3.Row` can hold.
fn is_falsy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::Bool(flag)) => !*flag,
        Some(Value::Int(number)) => *number == 0,
        Some(Value::Float(number)) => *number == 0.0,
        Some(Value::String(text)) => text.is_empty(),
        Some(Value::Array(items)) => items.is_empty(),
        Some(Value::Object(pairs)) => pairs.is_empty(),
    }
}

/// `database.py:1374-1391` — `get_progress`.
///
/// A special-set row always reports zeros even when `user_data` holds a nonzero
/// position (the golden `progress_special` covers it), and a missing movie is
/// **not** a 404: `total = 0` yields `{0, false, 0}`.
///
/// `progress_percent` is a **float** here — but this is `/api/progress/{id}`
/// (`get_progress`), NOT the detail or list responses. Those go through
/// `attach_progress`, which returns an **integer** via `python_round_to_i64`
/// (`int(round(...))` in Python). A3 measured both: detail gives `22`,
/// progress gives `22.058823529411764`. Getting these two confused is easy
/// because the field name is identical.
/// unlike the list endpoints' integer percent, because Python computes
/// `position / total * 100` without `round`.
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn get_progress(conn: &Connection, movie_id: i64) -> Result<ProgressSnapshot, QueryError> {
    let movie = get_movie_detail(conn, movie_id)?;
    let role = movie
        .as_ref()
        .and_then(|movie| movie.text("content_role"))
        .unwrap_or("");
    if role == CONTENT_ROLE_SPECIAL {
        return Ok(ProgressSnapshot::zero());
    }
    let row: Option<(i64, i64)> = conn
        .query_row(
            "SELECT playback_position_ticks, played FROM user_data WHERE user_id=? AND item_id=?",
            (WEB_USER_ID, movie_id.to_string()),
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map(Some)
        .or_else(|error| match error {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other),
        })?;
    let Some((ticks, played)) = row else {
        return Ok(ProgressSnapshot::zero());
    };
    let total = movie
        .as_ref()
        .and_then(|movie| movie.real("duration"))
        .unwrap_or(0.0);
    #[allow(clippy::cast_precision_loss)]
    let position = ticks as f64 / crate::queries::TICKS_PER_SECOND as f64;
    let total = duration_seconds_for_progress(total, position);
    let percent = if total != 0.0 {
        position / total * 100.0
    } else {
        0.0
    };
    Ok(ProgressSnapshot {
        position: Value::Float(position),
        played: played != 0,
        progress_percent: if played != 0 {
            Value::Int(100)
        } else {
            Value::Float(percent)
        },
    })
}

/// Response of `get_progress`.
///
/// The three members are [`Value`]s rather than `f64`/`bool` because Python's
/// **type** is part of the response and the goldens compare types:
///
/// | dataset | `position` | `progress_percent` |
/// |---|---|---|
/// | `progress_alpha` | `0.0` (float) | `100` (int, played) |
/// | `progress_beta` | `855.0` (float) | `15.0` (float) |
/// | `progress_special` | `0` (**int**) | `0` (int) |
/// | `progress_missing` | `0` (**int**) | `0` (int) |
///
/// The two `0`/`0.0` shapes come from different code paths in Python: the early
/// returns (`database.py:1377-1378`, `:1384-1385`) hand back the literals
/// `{"position": 0, …}`, while the computed path divides and gets a float.
#[derive(Debug, Clone, PartialEq)]
pub struct ProgressSnapshot {
    /// Position in seconds: `Int(0)` on the early-return paths, `Float` otherwise.
    pub position: Value,
    /// Whether `user_data.played` is set.
    pub played: bool,
    /// `Int(100)` when played, `Float(percent)` otherwise, `Int(0)` on the early
    /// returns.
    pub progress_percent: Value,
}

impl ProgressSnapshot {
    /// The all-zero snapshot Python returns for a special row or a missing movie.
    fn zero() -> Self {
        Self {
            position: Value::Int(0),
            played: false,
            progress_percent: Value::Int(0),
        }
    }

    /// The position in seconds, whatever representation it carries.
    #[must_use]
    pub fn position_seconds(&self) -> f64 {
        self.position.as_f64().unwrap_or(0.0)
    }

    /// The response object.
    #[must_use]
    pub fn to_value(&self) -> Value {
        Value::object([
            ("position", self.position.clone()),
            ("played", Value::Bool(self.played)),
            ("progress_percent", self.progress_percent.clone()),
        ])
    }
}
