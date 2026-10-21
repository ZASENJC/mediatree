//! Typed projections of the catalog tables (spec §9's "D2 只读库" row list).
//!
//! The query functions return [`Row`](crate::row::Row), because Python's
//! responses have a *dynamic* key set (35 columns for a list, 50 for a detail,
//! 56 when `javdb_cache` backfills — DIFF-027) and a fixed struct would either
//! drop keys or invent them. These structs are the other half of the bargain:
//! when a module wants to *reason* about a table rather than forward it, it can
//! decode a [`Row`] into one of these and get compile-time field names.
//!
//! Each struct has a [`TryFrom<&Row>`] impl so a caller can go from a query
//! result to typed fields without re-parsing JSON by hand, and `to_row` so it can
//! go back. Columns that are legitimately absent in some responses become
//! `Option`, and a missing *required* column is an error rather than a silent
//! default.

use crate::pyjson::Value;
use crate::row::Row;

/// Why a [`Row`] could not be decoded into a typed struct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingColumn {
    /// Name of the column the query did not select.
    pub column: &'static str,
}

impl std::fmt::Display for MissingColumn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "row does not contain `{}`; the query must select it",
            self.column
        )
    }
}

impl std::error::Error for MissingColumn {}

fn text(row: &Row, column: &'static str) -> Result<String, MissingColumn> {
    match row.get(column) {
        Some(Value::String(value)) => Ok(value.clone()),
        Some(Value::Null) | None => Err(MissingColumn { column }),
        Some(other) => Ok(crate::py_json_dumps(other)),
    }
}

fn opt_text(row: &Row, column: &'static str) -> Option<String> {
    match row.get(column) {
        Some(Value::String(value)) => Some(value.clone()),
        Some(Value::Int(value)) => Some(value.to_string()),
        Some(Value::Float(value)) => Some(crate::pyjson::py_json_dumps(&Value::Float(*value))),
        _ => None,
    }
}

fn integer(row: &Row, column: &'static str) -> Result<i64, MissingColumn> {
    row.integer(column).ok_or(MissingColumn { column })
}

fn opt_integer(row: &Row, column: &'static str) -> Option<i64> {
    row.integer(column)
}

fn opt_real(row: &Row, column: &'static str) -> Option<f64> {
    row.real(column)
}

/// `user_data` — playback progress.
///
/// `is_favorite` is deliberately **absent**: it is a dead column
/// (DIFF-017), never read and always written as 0. `play_count` is present
/// because E2's write path maintains it and tests assert on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserDataRow {
    /// `user_data.user_id` — always `"web"` in this single-user app.
    pub user_id: String,
    /// `user_data.item_id` — the movie id **as text** (there is no foreign key).
    pub item_id: String,
    /// `playback_position_ticks` — .NET `TimeSpan` ticks (10^7 per second).
    pub playback_position_ticks: i64,
    /// `play_count` — `1` after the first completion, never incremented again.
    pub play_count: i64,
    /// `played` — set once `position / duration >= 0.9`, never cleared.
    pub played: bool,
    /// `last_played_date`, refreshed only when a save is "recent".
    pub last_played_date: Option<String>,
    /// `updated_at`.
    pub updated_at: Option<String>,
}

impl TryFrom<&Row> for UserDataRow {
    type Error = MissingColumn;

    fn try_from(row: &Row) -> Result<Self, Self::Error> {
        Ok(Self {
            user_id: text(row, "user_id")?,
            item_id: text(row, "item_id")?,
            playback_position_ticks: integer(row, "playback_position_ticks")?,
            play_count: integer(row, "play_count")?,
            played: integer(row, "played")? != 0,
            last_played_date: opt_text(row, "last_played_date"),
            updated_at: opt_text(row, "updated_at"),
        })
    }
}

impl UserDataRow {
    /// Position in seconds.
    #[must_use]
    pub fn position_seconds(&self) -> f64 {
        #[allow(clippy::cast_precision_loss)]
        let seconds = self.playback_position_ticks as f64 / crate::queries::TICKS_PER_SECOND as f64;
        seconds
    }

    /// The row as an ordered [`Row`], in `user_data` column order.
    #[must_use]
    pub fn to_row(&self) -> Row {
        Row::from_fields([
            ("user_id", Value::from(self.user_id.as_str())),
            ("item_id", Value::from(self.item_id.as_str())),
            (
                "playback_position_ticks",
                Value::Int(self.playback_position_ticks),
            ),
            ("play_count", Value::Int(self.play_count)),
            ("played", Value::Int(i64::from(self.played))),
            (
                "last_played_date",
                self.last_played_date
                    .as_ref()
                    .map_or(Value::Null, |value| Value::from(value.as_str())),
            ),
            (
                "updated_at",
                self.updated_at
                    .as_ref()
                    .map_or(Value::Null, |value| Value::from(value.as_str())),
            ),
        ])
    }
}

/// `tags` — the only storage for favourites and manual "watched" marks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagRow {
    /// `movie_id`, which has `ON DELETE CASCADE` to `movies`.
    pub movie_id: i64,
    /// The tag itself: `favorite`, `watched`, `want_to_watch`, or free text.
    pub tag: String,
    /// `created_at`, `NULL` on rows written before the column existed
    /// (`migrations.py:69-75` skips the backfill when the `ALTER` fails).
    pub created_at: Option<String>,
}

impl TagRow {
    /// `database.py:1161-1167` — the tag value for favourites.
    pub const FAVORITE: &'static str = "favorite";
    /// `database.py:1362-1366` — the tag value for a manual "watched" mark.
    pub const WATCHED: &'static str = "watched";

    /// Whether this is the favourite tag.
    #[must_use]
    pub fn is_favorite(&self) -> bool {
        self.tag == Self::FAVORITE
    }

    /// Whether this is the watched tag.
    #[must_use]
    pub fn is_watched(&self) -> bool {
        self.tag == Self::WATCHED
    }
}

impl TryFrom<&Row> for TagRow {
    type Error = MissingColumn;

    fn try_from(row: &Row) -> Result<Self, Self::Error> {
        Ok(Self {
            movie_id: integer(row, "movie_id")?,
            tag: text(row, "tag")?,
            created_at: opt_text(row, "created_at"),
        })
    }
}

/// `folder_special_settings` — per-folder visibility of specials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderSpecialSettingRow {
    /// Library the folder belongs to.
    pub media_root: String,
    /// Folder path relative to the library root.
    pub folder_levels: String,
    /// Whether `/api/folder/specials` returns the rows.
    pub show_specials: bool,
}

impl TryFrom<&Row> for FolderSpecialSettingRow {
    type Error = MissingColumn;

    fn try_from(row: &Row) -> Result<Self, Self::Error> {
        Ok(Self {
            media_root: text(row, "media_root")?,
            folder_levels: text(row, "folder_levels")?,
            show_specials: integer(row, "show_specials")? != 0,
        })
    }
}

/// `categories` — user-defined collections, with `movie_ids` as a JSON array.
#[derive(Debug, Clone, PartialEq)]
pub struct CategoryRow {
    /// `categories.id`.
    pub id: i64,
    /// Display name.
    pub name: String,
    /// `movie_ids`, already decoded. A malformed value decodes to `[]`
    /// (`get_categories`) but **raises** when used as a filter
    /// (`get_movies`), because Python only guards one of the two.
    pub movie_ids: Vec<i64>,
    /// `created_at`.
    pub created_at: Option<String>,
}

impl TryFrom<&Row> for CategoryRow {
    type Error = MissingColumn;

    fn try_from(row: &Row) -> Result<Self, Self::Error> {
        let movie_ids = match row.get("movie_ids") {
            Some(Value::Array(items)) => items.iter().filter_map(Value::as_i64).collect(),
            _ => Vec::new(),
        };
        Ok(Self {
            id: integer(row, "id")?,
            name: text(row, "name")?,
            movie_ids,
            created_at: opt_text(row, "created_at"),
        })
    }
}

/// `library_settings` — one row per configured library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibrarySettingRow {
    /// Library root, which is also the primary key.
    pub media_root: String,
    /// Scraper name **after** `_valid_scraper` normalisation
    /// ([`crate::queries::valid_scraper`]).
    pub scraper: String,
    /// Optional TMDB key override.
    pub tmdb_key: Option<String>,
    /// Optional library password hash (never returned by the API).
    ///
    /// `verify_library_password_v2` prefers `library_passwords` and falls back
    /// here, so both tables must be read before concluding "no password".
    pub password_hash: Option<String>,
    /// `enabled`, `1`/`0` rather than a boolean (Python returns the raw column).
    pub enabled: i64,
}

impl TryFrom<&Row> for LibrarySettingRow {
    type Error = MissingColumn;

    fn try_from(row: &Row) -> Result<Self, Self::Error> {
        Ok(Self {
            media_root: text(row, "media_root")?,
            scraper: text(row, "scraper")?,
            tmdb_key: opt_text(row, "tmdb_key"),
            password_hash: opt_text(row, "password_hash"),
            enabled: integer(row, "enabled")?,
        })
    }
}

impl LibrarySettingRow {
    /// Whether the library is enabled (`enabled = 1`).
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.enabled != 0
    }
}

/// A `movies` row, typed for the columns the list responses always carry.
///
/// Only the fields a caller is likely to branch on are typed; the rest stay in
/// [`MovieRow::raw`] so nothing is lost. This is deliberate: `get_movie_detail`
/// returns 50-56 keys depending on cache hits (DIFF-027), and a "complete"
/// struct would have to invent the absent ones.
#[derive(Debug, Clone, PartialEq)]
pub struct MovieRow {
    /// `movies.id`.
    pub id: i64,
    /// Absolute path on disk; the upsert key.
    pub path: String,
    /// Extracted code (`ALPHA-001`, `SHOW-S01E01`, …).
    pub code: String,
    /// `content_role`, `main` or `special`.
    pub content_role: String,
    /// `media_root`.
    pub media_root: String,
    /// `folder_levels`.
    pub folder_levels: String,
    /// `duration` in seconds, when known.
    pub duration: Option<i64>,
    /// `tmdb_id`.
    pub tmdb_id: Option<i64>,
    /// `tmdb_type`.
    pub tmdb_type: Option<String>,
    /// `tmdb_season`.
    pub tmdb_season: Option<i64>,
    /// `tmdb_episode`.
    pub tmdb_episode: Option<i64>,
    /// `episode_number`, the locally parsed episode number.
    pub episode_number: Option<i64>,
    /// Every other selected column, untouched.
    pub raw: Row,
}

impl TryFrom<Row> for MovieRow {
    type Error = MissingColumn;

    fn try_from(row: Row) -> Result<Self, Self::Error> {
        Ok(Self {
            id: integer(&row, "id")?,
            path: text(&row, "path")?,
            code: text(&row, "code")?,
            content_role: opt_text(&row, "content_role").unwrap_or_else(|| "main".to_owned()),
            media_root: opt_text(&row, "media_root").unwrap_or_default(),
            folder_levels: opt_text(&row, "folder_levels").unwrap_or_default(),
            duration: opt_integer(&row, "duration"),
            tmdb_id: opt_integer(&row, "tmdb_id"),
            tmdb_type: opt_text(&row, "tmdb_type"),
            tmdb_season: opt_integer(&row, "tmdb_season"),
            tmdb_episode: opt_integer(&row, "tmdb_episode"),
            episode_number: opt_integer(&row, "episode_number"),
            raw: row,
        })
    }
}

impl MovieRow {
    /// Whether this is a special (extra/bonus) row.
    #[must_use]
    pub fn is_special(&self) -> bool {
        self.content_role == crate::queries::CONTENT_ROLE_SPECIAL
    }

    /// The episode number Python would use, `tmdb_episode` first
    /// (`database.py:470-472`).
    #[must_use]
    pub fn episode(&self) -> Option<i64> {
        self.tmdb_episode.or(self.episode_number)
    }

    /// `javdb_score`, when present.
    #[must_use]
    pub fn javdb_score(&self) -> Option<f64> {
        opt_real(&self.raw, "javdb_score")
    }

    /// `created_at`.
    #[must_use]
    pub fn created_at(&self) -> Option<String> {
        opt_text(&self.raw, "created_at")
    }

    /// `updated_at`.
    #[must_use]
    pub fn updated_at(&self) -> Option<String> {
        opt_text(&self.raw, "updated_at")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_data_row_decodes_and_reserialises() {
        let row = Row::from_fields([
            ("user_id", Value::from("web")),
            ("item_id", Value::from("1")),
            ("playback_position_ticks", Value::Int(0)),
            ("play_count", Value::Int(2)),
            ("is_favorite", Value::Int(1)),
            ("played", Value::Int(1)),
            ("last_played_date", Value::from("2024-01-05 00:00:00")),
            ("updated_at", Value::from("2024-01-01 00:00:00")),
        ]);
        let typed = UserDataRow::try_from(&row).expect("decode");
        assert_eq!(typed.user_id, "web");
        assert_eq!(typed.play_count, 2);
        assert!(typed.played);
        assert_eq!(typed.position_seconds(), 0.0);
        // `is_favorite` is dropped: DIFF-017 keeps it out of every reader.
        assert!(!typed.to_row().contains("is_favorite"));
    }

    #[test]
    fn tag_row_recognises_the_two_semantic_tags() {
        let favorite = TagRow::try_from(&Row::from_fields([
            ("movie_id", Value::Int(1)),
            ("tag", Value::from("favorite")),
            ("created_at", Value::from("2024-01-02 00:00:00")),
        ]))
        .expect("decode");
        assert!(favorite.is_favorite());
        assert!(!favorite.is_watched());

        // A legacy row without `created_at` decodes with `None`.
        let watched = TagRow::try_from(&Row::from_fields([
            ("movie_id", Value::Int(4)),
            ("tag", Value::from("watched")),
            ("created_at", Value::Null),
        ]))
        .expect("decode");
        assert!(watched.is_watched());
        assert_eq!(watched.created_at, None);
    }

    #[test]
    fn missing_required_columns_are_errors() {
        let error = TagRow::try_from(&Row::from_fields([("movie_id", Value::Int(1))]))
            .expect_err("`tag` was not selected");
        assert_eq!(error.column, "tag");
        assert!(error.to_string().contains("must select"));
    }

    #[test]
    fn category_row_decodes_movie_ids() {
        let row = Row::from_fields([
            ("id", Value::Int(1)),
            ("name", Value::from("cat-all")),
            (
                "movie_ids",
                Value::Array(vec![Value::Int(1), Value::Int(2), Value::Int(13)]),
            ),
            ("created_at", Value::from("2024-01-01 00:00:00")),
        ]);
        let typed = CategoryRow::try_from(&row).expect("decode");
        assert_eq!(typed.movie_ids, vec![1, 2, 13]);
    }

    #[test]
    fn library_setting_row_defaults_scraper_from_the_column() {
        let row = Row::from_fields([
            ("media_root", Value::from("/media/library")),
            ("scraper", Value::from("tmdb_movie")),
            ("tmdb_key", Value::from("")),
            ("password_hash", Value::Null),
            ("enabled", Value::Int(0)),
        ]);
        let typed = LibrarySettingRow::try_from(&row).expect("decode");
        assert!(!typed.is_enabled());
        assert_eq!(typed.password_hash, None);
    }

    #[test]
    fn movie_row_keeps_every_column_and_flags_specials() {
        let row = Row::from_fields([
            ("id", Value::Int(12)),
            (
                "path",
                Value::from("/media/library/Show/sp/bonus-trailer.mkv"),
            ),
            ("code", Value::from("bonus-trailer")),
            ("content_role", Value::from("special")),
            ("media_root", Value::from("/media/library")),
            ("folder_levels", Value::from("Show/sp")),
            ("duration", Value::Int(600)),
            ("tmdb_id", Value::Null),
            ("tmdb_type", Value::Null),
            ("tmdb_season", Value::Null),
            ("tmdb_episode", Value::Null),
            ("episode_number", Value::Int(3)),
            ("javdb_score", Value::Float(4.5)),
            ("created_at", Value::from("2024-06-15 12:00:00")),
            ("updated_at", Value::from("2024-06-15 12:00:00")),
        ]);
        let typed = MovieRow::try_from(row).expect("decode");
        assert!(typed.is_special());
        assert_eq!(typed.episode(), Some(3));
        assert_eq!(typed.javdb_score(), Some(4.5));
        assert_eq!(typed.duration, Some(600));
        assert!(typed.raw.contains("path"));
    }
}
