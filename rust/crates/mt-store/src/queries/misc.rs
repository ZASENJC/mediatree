//! The remaining catalog reads: categories, media roots, library settings,
//! library passwords, `has_any_library_setting` and the review queue
//! (`database.py:1126-1138`, `:1222-1300`, `:1394-1398`, `:1470-1500`).

use rusqlite::Connection;

use crate::pyjson::Value;
use crate::queries::{query_map, query_scalar, Param, QueryError};
use crate::row::{Column, Row};
use crate::sql::REVIEW_QUEUE_COLUMNS;

/// `database.py:1126-1138` — `get_categories`.
///
/// `movie_ids` is decoded into an array; invalid JSON becomes `[]`.
/// Ordered `created_at DESC` with no secondary key (DIFF-029 territory: two
/// categories created in the same second come back in table order).
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn get_categories(conn: &Connection) -> Result<Vec<Row>, QueryError> {
    let columns = [
        Column::integer("id"),
        Column::text("name"),
        Column::text("movie_ids"),
        Column::text("created_at"),
    ];
    let mut rows = query_map(
        conn,
        "SELECT * FROM categories ORDER BY created_at DESC",
        &[],
        |row| Row::read(row, &columns),
    )?;
    for row in rows.iter_mut() {
        let decoded = match row.get("movie_ids") {
            Some(Value::String(raw)) => match crate::pyjson_parse::parse_json(raw) {
                Ok(value @ Value::Array(_)) => value,
                _ => Value::Array(Vec::new()),
            },
            _ => Value::Array(Vec::new()),
        };
        row.set("movie_ids", decoded);
    }
    Ok(rows)
}

/// `database.py:1222-1238` — `get_media_roots`.
///
/// One entry per non-empty `media_root`, with the collapsed film count from
/// [`crate::sql::display_media_count_expr`] and the label taken from the last
/// path segment (`Path(root).name`, which is `""` for `/`).
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn get_media_roots(conn: &Connection) -> Result<Vec<MediaRoot>, QueryError> {
    let expr = crate::sql::display_media_count_expr("");
    let sql = format!(
        "SELECT media_root, {expr} as cnt FROM movies \
         WHERE media_root != '' AND {} GROUP BY media_root",
        crate::sql::MAIN_CONTENT_WHERE
    );
    let rows = query_map(conn, &sql, &[], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
    })?;
    Ok(rows
        .into_iter()
        .map(|(path, movie_count)| MediaRoot {
            label: path
                .rsplit('/')
                .find(|segment| !segment.is_empty())
                .unwrap_or("")
                .to_owned(),
            path,
            movie_count,
        })
        .collect())
}

/// One entry of `get_media_roots`. `label` is the last path segment, or the path
/// itself when it has none (Python: `Path(root).name or root`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaRoot {
    /// Directory path, i.e. the `media_root` value.
    pub path: String,
    /// Display label.
    pub label: String,
    /// Collapsed film count.
    pub movie_count: i64,
}

impl MediaRoot {
    /// The response object.
    #[must_use]
    pub fn to_value(&self) -> Value {
        let label = if self.label.is_empty() {
            self.path.as_str()
        } else {
            self.label.as_str()
        };
        Value::object([
            ("path", Value::from(self.path.as_str())),
            ("label", Value::from(label)),
            ("movie_count", Value::Int(self.movie_count)),
        ])
    }
}

/// `database.py:1241-1245` — `get_library_passwords`.
///
/// Returns only the roots; the hashes never leave the storage layer.
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn get_library_passwords(conn: &Connection) -> Result<Vec<String>, QueryError> {
    query_map(
        conn,
        "SELECT media_root FROM library_passwords",
        &[],
        |row| row.get::<_, String>(0),
    )
    .map_err(QueryError::from)
}

/// `database.py:1443-1467` — the first half of `verify_library_password_v2`.
///
/// Returns the stored hash for one library, or `None` when the library has no
/// row. Callers MUST fall back to
/// [`crate::rows::LibrarySettingRow::password_hash`] before concluding that a
/// library has no password: Python reads `library_passwords` first and
/// `library_settings` second, and a library configured through the settings
/// path has a row only in the latter.
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn get_library_password_hash(
    conn: &Connection,
    media_root: &str,
) -> Result<Option<String>, QueryError> {
    let mut stmt = conn
        .prepare("SELECT password_hash FROM library_passwords WHERE media_root=?")
        .map_err(QueryError::from)?;
    let mut rows = stmt.query([media_root]).map_err(QueryError::from)?;
    match rows.next().map_err(QueryError::from)? {
        Some(row) => Ok(Some(row.get::<_, String>(0).map_err(QueryError::from)?)),
        None => Ok(None),
    }
}

/// What the caller must tell [`valid_scraper`] about the runtime configuration.
///
/// `database.py:99-106` resolves a `library_settings.scraper` value against
/// three runtime facts that do **not** come from the catalog database: whether
/// built-in scrapers are enabled at all, which built-in names exist, and whether
/// an uploaded plugin with that name is enabled. Passing them in keeps the
/// storage layer free of `settings` lookups (and keeps the function testable).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScraperAvailability {
    /// `settings.enable_builtin_scraper_plugins`.
    pub builtin_enabled: bool,
    /// `scraper_plugins.BUILTIN_SCRAPER_PLUGIN_NAMES`.
    pub builtin_names: Vec<String>,
    /// Names of built-in plugins the operator disabled or hid
    /// (`scraper_plugins` rows with `builtin=1`).
    pub disabled_builtins: Vec<String>,
    /// Names of enabled uploaded plugins (`builtin=0, enabled=1, deleted!=1`), without the
    /// Python ones: they cannot run any more (DIFF-014).
    pub enabled_plugins: Vec<String>,
    /// `default_scraper_name_sync()`'s result, used as the last resort.
    pub default_scraper: String,
}

impl Default for ScraperAvailability {
    fn default() -> Self {
        Self {
            builtin_enabled: true,
            builtin_names: vec![
                "auto".to_owned(),
                "none".to_owned(),
                "tmdb_movie".to_owned(),
                "tmdb_tv".to_owned(),
                "tmdb_collection".to_owned(),
                "bangumi".to_owned(),
                "javdatabase".to_owned(),
            ],
            disabled_builtins: Vec::new(),
            enabled_plugins: Vec::new(),
            default_scraper: "auto".to_owned(),
        }
    }
}

impl ScraperAvailability {
    /// Reads the plugin table. `builtin_enabled` is the deployment switch
    /// `ENABLE_BUILTIN_SCRAPER_PLUGINS`.
    ///
    /// # Errors
    ///
    /// Propagates SQLite failures.
    pub fn load(conn: &Connection, builtin_enabled: bool) -> Result<Self, QueryError> {
        let rows: Vec<(String, bool, bool)> = query_map(
            conn,
            "SELECT name, COALESCE(builtin, 0)!=0, \
             COALESCE(enabled, 0)!=0 AND COALESCE(deleted, 0)=0 \
             AND (COALESCE(builtin, 0)!=0 OR COALESCE(entrypoint, '') NOT LIKE '%.py') \
             FROM scraper_plugins ORDER BY name",
            &[],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        let mut availability = Self {
            builtin_enabled,
            ..Self::default()
        };
        for (name, builtin, live) in rows {
            match (builtin, live) {
                (true, false) => availability.disabled_builtins.push(name),
                (false, true) => availability.enabled_plugins.push(name),
                _ => {}
            }
        }
        availability.default_scraper = availability.default_excluding(None);
        Ok(availability)
    }

    /// `scraper_plugins.py:122-140` — `default_scraper_name_sync(exclude)`.
    #[must_use]
    pub fn default_excluding(&self, excluded: Option<&str>) -> String {
        const PREFERRED: [&str; 7] = [
            "auto",
            "tmdb_movie",
            "tmdb_tv",
            "tmdb_collection",
            "bangumi",
            "javdatabase",
            "none",
        ];
        let allowed = |name: &str| excluded != Some(name);
        let builtin = |name: &&str| {
            self.builtin_enabled
                && !self.disabled_builtins.iter().any(|blocked| blocked == name)
                && allowed(name)
        };
        if let Some(name) = PREFERRED.iter().copied().find(builtin) {
            return name.to_owned();
        }
        self.enabled_plugins
            .iter()
            .find(|name| allowed(name.as_str()))
            .or(self.enabled_plugins.first())
            .map_or_else(|| "none".to_owned(), Clone::clone)
    }
}

/// `database.py:99-106` — `_valid_scraper`.
///
/// The normalisations, in order: a `None`/empty value becomes `"auto"`; the
/// value is stripped and lower-cased; the legacy alias `"tmdb"` becomes
/// `"tmdb_movie"`; a built-in name that is enabled is kept; an enabled uploaded
/// plugin with that name is kept; anything else falls back to the default
/// scraper. The golden `library_settings_all.json` depends on the `"tmdb"` →
/// `"tmdb_movie"` step (the fixture stores `'tmdb'`).
#[must_use]
pub fn valid_scraper(scraper: Option<&str>, availability: &ScraperAvailability) -> String {
    let value = scraper
        .filter(|value| !value.is_empty())
        .unwrap_or("auto")
        .trim()
        .to_lowercase();
    if value == "tmdb" {
        return "tmdb_movie".to_owned();
    }
    if availability.builtin_enabled
        && availability.builtin_names.iter().any(|name| name == &value)
        && !availability
            .disabled_builtins
            .iter()
            .any(|name| name == &value)
    {
        return value;
    }
    if availability
        .enabled_plugins
        .iter()
        .any(|name| name == &value)
    {
        return value;
    }
    availability.default_scraper.clone()
}

/// `database.py:1278-1288` — `get_library_settings(media_root)`.
///
/// `None` when the root has no row, and `None` for an empty `media_root`
/// (Python returns early instead of querying), which the golden
/// `library_settings_empty.json` records as `null`.
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn get_library_settings(
    conn: &Connection,
    media_root: &str,
    availability: &ScraperAvailability,
) -> Result<Option<Row>, QueryError> {
    if media_root.is_empty() {
        return Ok(None);
    }
    let columns = library_settings_columns();
    let mut statement = conn.prepare("SELECT * FROM library_settings WHERE media_root=?")?;
    let mut rows = statement.query([media_root])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let mut data = Row::read(row, &columns)?;
    let normalized = valid_scraper(data.text("scraper"), availability);
    data.set("scraper", Value::String(normalized));
    Ok(Some(data))
}

/// `database.py:1291-1300` — `get_all_library_settings`.
///
/// No `ORDER BY` (DIFF-029): the order is the table's physical order, which the
/// golden preserves. Callers that compare should align by `media_root`.
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn get_all_library_settings(
    conn: &Connection,
    availability: &ScraperAvailability,
) -> Result<Vec<Row>, QueryError> {
    let columns = library_settings_columns();
    let mut rows = query_map(conn, "SELECT * FROM library_settings", &[], |row| {
        Row::read(row, &columns)
    })?;
    for row in rows.iter_mut() {
        let normalized = valid_scraper(row.text("scraper"), availability);
        row.set("scraper", Value::String(normalized));
    }
    Ok(rows)
}

fn library_settings_columns() -> [Column; 5] {
    [
        Column::text("media_root"),
        Column::text("scraper"),
        Column::text("tmdb_key"),
        Column::text("password_hash"),
        Column::integer("enabled"),
    ]
}

/// `database.py:1394-1398` — `has_any_library_setting`.
///
/// Drives `GET /api/setup/status`'s `needs_setup`.
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn has_any_library_setting(conn: &Connection) -> Result<bool, QueryError> {
    let count: i64 = query_scalar(conn, "SELECT COUNT(*) as cnt FROM library_settings", &[])?;
    Ok(count > 0)
}

/// `database.py:1470-1500` — `get_review_queue`.
///
/// **Differs from Python on purpose.** DIFF-019 (approved) adds
/// `COALESCE(content_role, 'main') != 'special'` to both the count and the page,
/// because the upstream `pending_review` UPDATE (`scanner.py:731,1145`) tags
/// specials too and they then leak into the review queue. The golden
/// `review_queue.json` was recorded before the fix, so the integration test
/// compares against it with the special rows excluded.
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn get_review_queue(
    conn: &Connection,
    limit: i64,
    offset: i64,
) -> Result<ReviewQueue, QueryError> {
    let where_sql = format!(
        " WHERE pending_review=1 AND {}",
        crate::sql::MAIN_CONTENT_WHERE
    );
    let total: i64 = query_scalar(
        conn,
        &format!("SELECT COUNT(*) FROM movies{where_sql}"),
        &[],
    )?;
    let sql = format!(
        "SELECT {REVIEW_QUEUE_COLUMNS} FROM movies{where_sql} ORDER BY updated_at DESC LIMIT ? OFFSET ?"
    );
    let mut movies = query_map(
        conn,
        &sql,
        &[Param::Int(limit), Param::Int(offset)],
        Row::read_all,
    )?;
    for movie in movies.iter_mut() {
        if let Some(Value::String(raw)) = movie.get("review_candidates").cloned() {
            if !raw.is_empty() {
                if let Ok(parsed) = crate::pyjson_parse::parse_json(&raw) {
                    movie.set("review_candidates", parsed);
                }
            }
        }
    }
    Ok(ReviewQueue { movies, total })
}

/// Response of `get_review_queue`.
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewQueue {
    /// The page's rows.
    pub movies: Vec<Row>,
    /// How many rows are pending, before paging.
    pub total: i64,
}

impl ReviewQueue {
    /// The response object.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_scraper_normalises_the_legacy_tmdb_alias() {
        let availability = ScraperAvailability::default();
        assert_eq!(valid_scraper(Some("tmdb"), &availability), "tmdb_movie");
        assert_eq!(valid_scraper(Some("auto"), &availability), "auto");
        assert_eq!(valid_scraper(None, &availability), "auto");
        assert_eq!(valid_scraper(Some(""), &availability), "auto");
        assert_eq!(valid_scraper(Some("  AUTO "), &availability), "auto");
    }

    #[test]
    fn valid_scraper_falls_back_when_unknown_or_disabled() {
        let mut availability = ScraperAvailability {
            default_scraper: "none".to_owned(),
            ..ScraperAvailability::default()
        };
        assert_eq!(valid_scraper(Some("mystery"), &availability), "none");

        availability.disabled_builtins.push("bangumi".to_owned());
        assert_eq!(valid_scraper(Some("bangumi"), &availability), "none");

        // An uploaded plugin with that name is kept as-is.
        availability.enabled_plugins.push("my-plugin".to_owned());
        assert_eq!(valid_scraper(Some("my-plugin"), &availability), "my-plugin");
    }

    #[test]
    fn valid_scraper_respects_the_builtin_switch() {
        let mut availability = ScraperAvailability {
            builtin_enabled: false,
            default_scraper: "auto".to_owned(),
            ..ScraperAvailability::default()
        };
        // With built-ins off, `auto` is not "available"; the default is returned.
        assert_eq!(valid_scraper(Some("auto"), &availability), "auto");
        availability.default_scraper = "none".to_owned();
        assert_eq!(valid_scraper(Some("bangumi"), &availability), "none");
    }

    #[test]
    fn media_root_label_uses_the_last_segment() {
        let root = MediaRoot {
            path: "/media/library".to_owned(),
            label: "library".to_owned(),
            movie_count: 17,
        };
        assert_eq!(
            crate::py_json_dumps(&root.to_value()),
            r#"{"path": "/media/library", "label": "library", "movie_count": 17}"#
        );
    }
}
