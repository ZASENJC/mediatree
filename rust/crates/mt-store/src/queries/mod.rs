//! Typed read queries ported from `backend/app/database.py` (task card D2).
//!
//! The spec is `docs/rust-refactor/specs/catalog-queries.md` (B6): 212 rules, 88
//! golden datasets. Every function here is named after its Python counterpart so
//! a reviewer can put them side by side; the module split follows the spec's own
//! sections:
//!
//! | module | Python | spec |
//! |---|---|---|
//! | [`movies`] | `get_movies`, `search_movies`, `_attach_progress`, `_decorate_*` | §2.2-2.4, §3.1.1-3.1.2, §3.1.4 |
//! | [`recent`] | `get_recent_watched` and the six helpers it drives | §2.8, §3.1.3 |
//! | [`tree`] | `get_folder_tree_from_db`, `_normalize_cover_path` | §0 Q3.2-Q3.4 |
//! | [`detail`] | `get_movie_detail`, `get_folder_specials`, `get_progress` | §2.5, §2.6, §2.9 |
//! | [`misc`] | `get_categories`, `get_media_roots`, `get_library_*`, `has_any_library_setting`, `get_review_queue`, `_valid_scraper` | §2.11-2.13 |
//!
//! # The four rules that are easy to get wrong
//!
//! 1. **Special-set filtering.** Every list query starts from
//!    `COALESCE(content_role, 'main') != 'special'` ([`crate::sql::MAIN_CONTENT_WHERE`]).
//!    `get_review_queue` is the one documented exception: DIFF-019 (approved)
//!    adds the filter there, so the Rust version differs from Python on purpose.
//! 2. **`LIKE` escaping.** `\` → `\\`, `%` → `\%`, `_` → `\_`, always together
//!    with `ESCAPE '\'` ([`crate::sql::escape_like`]).
//! 3. **`limit < 0` / `offset < 0` differ per endpoint** (DIFF-024, not yet
//!    approved). `get_movies` binds them straight into `LIMIT ? OFFSET ?`, so
//!    SQLite's permissive reading applies (negative limit = unlimited, negative
//!    offset = 0); `get_recent_watched` clamps them with `max(0, …)`. Both are
//!    reproduced as Python does them.
//! 4. **`round()` is banker's rounding** (DIFF-023), hence
//!    [`crate::sql::python_round_to_i64`] rather than `f64::round`.
//!
//! # Connection
//!
//! Every function takes a plain [`rusqlite::Connection`]. Production callers pass
//! [`crate::ReadOnlyStore::connection`], which carries the authorizer, so a query
//! that reads a column outside the module's manifest grant fails at `prepare`
//! time. Tests may pass any connection, including an in-memory one.

pub mod artwork;
pub mod backdrops;
pub mod detail;
mod folder_titles;
pub mod library;
pub mod metadata;
pub mod misc;
pub mod movies;
pub mod playback;
pub mod recent;
mod row_helpers;
pub mod scan;
pub mod subtitles;
pub mod tree;
pub mod watcher;

use rusqlite::types::Value as SqlValue;
use rusqlite::Connection;

pub use backdrops::{find_folder_backdrop, parse_tmdb_marker, FolderBackdropLookup};
pub use detail::{
    get_folder_specials, get_movie_detail, get_progress, FolderSpecials, ProgressSnapshot,
};
pub use misc::{
    get_all_library_settings, get_categories, get_library_password_hash, get_library_passwords,
    get_library_settings, get_media_roots, get_review_queue, has_any_library_setting,
    valid_scraper, MediaRoot, ReviewQueue, ScraperAvailability,
};
pub use movies::{
    attach_progress, attach_tags_and_progress, decorate_local_episode_fields,
    decorate_special_movie_fields, get_movies, search_movies, MoviePage, MovieQuery,
};
pub use recent::get_recent_watched;
pub use tree::{
    get_folder_tree_from_db, normalize_cover_path, FolderNode, FolderTreeOptions, RandomCoverMode,
};

/// Errors from the typed query layer.
#[derive(Debug)]
pub enum QueryError {
    /// Any SQLite failure (including an authorizer denial, which surfaces as
    /// `SQLITE_AUTH` during `prepare`).
    Sqlite(rusqlite::Error),
    /// A JSON TEXT column held something Python's `json.loads` rejects.
    ///
    /// Python raises and the request becomes a 500 (`database.py:315` for
    /// `categories.movie_ids`); every other JSON column is decoded with a
    /// swallow-and-default helper instead.
    InvalidJson {
        /// Column that failed to decode.
        column: &'static str,
    },
}

impl std::fmt::Display for QueryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            QueryError::Sqlite(error) => write!(f, "catalog query failed: {error}"),
            QueryError::InvalidJson { column } => {
                write!(f, "catalog query failed: invalid JSON in `{column}`")
            }
        }
    }
}

impl std::error::Error for QueryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            QueryError::Sqlite(error) => Some(error),
            QueryError::InvalidJson { .. } => None,
        }
    }
}

impl From<rusqlite::Error> for QueryError {
    fn from(error: rusqlite::Error) -> Self {
        QueryError::Sqlite(error)
    }
}

/// `database.py:9` — the single-user id every `user_data` row is keyed by.
pub const WEB_USER_ID: &str = "web";

/// `database.py:10` — `pos / total >= 0.9` counts as watched (`>=`, not `>`).
pub const WATCHED_THRESHOLD: f64 = 0.9;

/// `database.py:11` — "recent enough to continue" needs **strictly more** than
/// this many seconds; exactly 60.0 is excluded on both sides.
pub const CONTINUE_WATCHING_MIN_SECONDS: i64 = 60;

/// `database.py:12` — the `last_played_date >= datetime('now', '-14 days')` window.
pub const CONTINUE_WATCHING_MAX_AGE_DAYS: i64 = 14;

/// `database.py:13` — the value of `content_role` for normal rows.
pub const CONTENT_ROLE_MAIN: &str = "main";

/// `database.py:14` — the value of `content_role` for extras/specials.
pub const CONTENT_ROLE_SPECIAL: &str = "special";

/// .NET `TimeSpan` ticks per second, the unit `user_data.playback_position_ticks`
/// stores (`database.py:385,565,1347`).
pub const TICKS_PER_SECOND: i64 = 10_000_000;

/// A bound SQL parameter, so the dynamic `WHERE` builders stay typo-proof.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Param {
    Text(String),
    Int(i64),
}

impl Param {
    fn text(value: impl Into<String>) -> Self {
        Param::Text(value.into())
    }

    fn to_sql(&self) -> SqlValue {
        match self {
            Param::Text(value) => SqlValue::Text(value.clone()),
            Param::Int(value) => SqlValue::Integer(*value),
        }
    }
}

/// Runs `sql` and maps every row through `map`.
pub(crate) fn query_map<T, F>(
    conn: &Connection,
    sql: &str,
    params: &[Param],
    mut map: F,
) -> rusqlite::Result<Vec<T>>
where
    F: FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
{
    let mut statement = conn.prepare(sql)?;
    let bound = bind(params);
    let mut rows = statement.query(rusqlite::params_from_iter(bound))?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(map(row)?);
    }
    Ok(out)
}

/// Runs `sql` and returns the first column of the first row.
pub(crate) fn query_scalar<T: rusqlite::types::FromSql>(
    conn: &Connection,
    sql: &str,
    params: &[Param],
) -> rusqlite::Result<T> {
    let mut statement = conn.prepare(sql)?;
    let bound = bind(params);
    statement.query_row(rusqlite::params_from_iter(bound), |row| row.get(0))
}

fn bind(params: &[Param]) -> Vec<SqlValue> {
    params.iter().map(Param::to_sql).collect()
}

/// `?` placeholders for an `IN (…)` list of `count` values.
pub(crate) fn placeholders(count: usize) -> String {
    let mut out = String::new();
    for index in 0..count {
        if index > 0 {
            out.push(',');
        }
        out.push('?');
    }
    out
}
