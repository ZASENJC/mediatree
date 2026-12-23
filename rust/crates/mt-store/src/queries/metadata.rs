//! What the metadata module reads (`scanner.py`, `tmdb.py`, `scraper_plugins.py`).
//!
//! Folder names are matched literally here, while Python lets `%` and `_` in a name act
//! as wildcards (DIFF-073, DIFF-085). Specials never take part.

use rusqlite::Connection;

use crate::pyjson::Value;
use crate::queries::detail::fill_from_javdb_cache;
use crate::queries::movies::decorate_special_movie_fields;
use crate::queries::{query_map, query_scalar, Param, QueryError};
use crate::row::Row;
use crate::sql::{below, is_library_root, IN_FOLDER, IN_LIBRARY_ROOT, MAIN_CONTENT_WHERE};

/// Which rows a folder stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderReach {
    /// Only rows directly in the folder.
    Exact,
    /// Only rows in its subfolders, at any depth.
    Below,
    /// Both.
    Subtree,
}

impl FolderReach {
    fn condition(self) -> &'static str {
        match self {
            Self::Exact => "folder_levels=?",
            Self::Below => "folder_levels>=? AND folder_levels<?",
            Self::Subtree => IN_FOLDER,
        }
    }

    fn params(self, folder: &str) -> Vec<Param> {
        let exact = Param::text(folder);
        let [lower, upper] = below(folder).map(Param::text);
        match self {
            Self::Exact => vec![exact],
            Self::Below => vec![lower, upper],
            Self::Subtree => vec![exact, lower, upper],
        }
    }
}

fn folder_where(media_root: &str, folder: &str, reach: FolderReach) -> (String, Vec<Param>) {
    let (condition, mut params) = if is_library_root(Some(folder)) && reach != FolderReach::Below {
        (IN_LIBRARY_ROOT, Vec::new())
    } else {
        (reach.condition(), reach.params(folder))
    };
    params.push(Param::text(media_root));
    let sql = format!("{condition} AND media_root=? AND {MAIN_CONTENT_WHERE}");
    (sql, params)
}

/// The next `limit` movies of a library after the id `after`, in id order: what an
/// automatic scrape looks at (`scanner.py:519-544`).
///
/// Python skips files directly under the root of the library (DIFF-122). It also keeps one
/// movie per folder, so episodes added to a scraped folder were never completed
/// (DIFF-114). A whole library can take hundreds of megabytes, hence the pages.
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn scrape_targets(
    conn: &Connection,
    media_root: &str,
    after: i64,
    limit: i64,
) -> Result<Vec<Row>, QueryError> {
    let sql = format!(
        "SELECT id, code, folder_levels, path, title, cover_local, cover_remote, \
         javdb_url, local_metadata, tmdb_id, tmdb_type, tmdb_season, tmdb_episode, \
         clean_title, episode_number, display_title, source_id, bangumi_id, javdb_id, \
         scraper_source FROM movies WHERE media_root=? AND id>? \
         AND {MAIN_CONTENT_WHERE} ORDER BY id LIMIT ?"
    );
    let params = [
        Param::text(media_root),
        Param::Int(after),
        Param::Int(limit),
    ];
    Ok(query_map(conn, &sql, &params, Row::read_all)?)
}

/// Episodes matched to a TMDB series, in folders that changed in the last `days` days, whose
/// title is missing or contains the episode number and so may be a placeholder (DIFF-119).
/// `folder_season` is the season stored for the folder.
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn untitled_episodes(conn: &Connection, days: u32) -> Result<Vec<Row>, QueryError> {
    let sql = format!(
        "SELECT id, media_root, folder_levels, path, code, tmdb_id, source_id, scraper_source, \
         tmdb_episode, episode_title, episode_overview, episode_still, episode_still_local, \
         (SELECT tmdb_season FROM movies AS first WHERE first.media_root=movies.media_root \
          AND first.folder_levels=movies.folder_levels AND {MAIN_CONTENT_WHERE} \
          ORDER BY id LIMIT 1) AS folder_season \
         FROM movies WHERE tmdb_type='tv' AND COALESCE(tmdb_id, 0)!=0 \
         AND (COALESCE(episode_title, '')='' OR INSTR(episode_title, tmdb_episode)>0) \
         AND created_at>=date('now', ?) AND {MAIN_CONTENT_WHERE} \
         ORDER BY id"
    );
    let since = Param::text(format!("-{days} days"));
    Ok(query_map(conn, &sql, &[since], Row::read_all)?)
}

/// One movie with every stored column, undecorated (`scanner.py:1024`, `:1203`).
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn stored_movie(conn: &Connection, movie_id: i64) -> Result<Option<Row>, QueryError> {
    let sql = "SELECT * FROM movies WHERE id=?";
    let rows = query_map(conn, sql, &[Param::Int(movie_id)], Row::read_all)?;
    Ok(rows.into_iter().next())
}

/// The `tmdb_id`, `tmdb_type` and `cover_remote` that the detail page shows for a movie
/// (`main.py:640`), without the tags and watch progress that `get_movie_detail` reads.
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn movie_artwork(conn: &Connection, movie_id: i64) -> Result<Option<Row>, QueryError> {
    let Some(mut movie) = stored_movie(conn, movie_id)? else {
        return Ok(None);
    };
    decorate_special_movie_fields(std::slice::from_mut(&mut movie));
    fill_from_javdb_cache(conn, &mut movie)?;
    let mut artwork = Row::default();
    for column in ["tmdb_id", "tmdb_type", "cover_remote"] {
        artwork.set(column, movie.take(column).unwrap_or(Value::Null));
    }
    Ok(Some(artwork))
}

/// How many movies a folder has (`scanner.py:1383-1400`).
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn folder_movie_count(
    conn: &Connection,
    media_root: &str,
    folder: &str,
    reach: FolderReach,
) -> Result<i64, QueryError> {
    let (condition, params) = folder_where(media_root, folder, reach);
    let sql = format!("SELECT COUNT(*) FROM movies WHERE {condition}");
    Ok(query_scalar(conn, &sql, &params)?)
}

/// The row that stands for a folder: one directly in it if there is any, otherwise the
/// first subfolder's (`scanner.py:1307`, `:1405`, `:1438`, `:1591`, `:1616`).
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn folder_representative(
    conn: &Connection,
    media_root: &str,
    folder: &str,
    reach: FolderReach,
) -> Result<Option<Row>, QueryError> {
    let (condition, mut params) = folder_where(media_root, folder, reach);
    params.push(Param::text(folder));
    let sql = format!(
        "SELECT * FROM movies WHERE {condition} \
         ORDER BY folder_levels != ?, folder_levels, id LIMIT 1"
    );
    Ok(query_map(conn, &sql, &params, Row::read_all)?
        .into_iter()
        .next())
}

/// Every folder below `parent` that holds movies, in name order (`scanner.py:1319`,
/// `tmdb.py:668`).
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn folders_below(
    conn: &Connection,
    media_root: &str,
    parent: &str,
) -> Result<Vec<String>, QueryError> {
    let (condition, params) = folder_where(media_root, parent, FolderReach::Below);
    let sql = format!(
        "SELECT DISTINCT folder_levels FROM movies WHERE {condition} ORDER BY folder_levels"
    );
    Ok(query_map(conn, &sql, &params, |row| row.get(0))?)
}

/// A file to match against a season's episode list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpisodeFile {
    /// `movies.id`.
    pub id: i64,
    /// Absolute path.
    pub path: String,
    /// The stored code.
    pub code: Option<String>,
}

/// The files a folder stands for (`tmdb.py:566`, `:741`).
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn episode_files(
    conn: &Connection,
    media_root: &str,
    folder: &str,
    reach: FolderReach,
) -> Result<Vec<EpisodeFile>, QueryError> {
    let (condition, params) = folder_where(media_root, folder, reach);
    let sql = format!("SELECT id, path, code FROM movies WHERE {condition} ORDER BY id");
    Ok(query_map(conn, &sql, &params, |row| {
        Ok(EpisodeFile {
            id: row.get(0)?,
            path: row.get(1)?,
            code: row.get(2)?,
        })
    })?)
}

/// What an already matched sibling season contributes to a merge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatchedSeason {
    /// Files with a TMDB episode number.
    pub episodes: i64,
    /// The TMDB season of the first file that has one.
    pub season: Option<i64>,
}

/// How far a sibling folder is matched (`tmdb.py:705-735`).
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn matched_season(
    conn: &Connection,
    media_root: &str,
    folder: &str,
) -> Result<MatchedSeason, QueryError> {
    let (condition, params) = folder_where(media_root, folder, FolderReach::Subtree);
    let count =
        format!("SELECT COUNT(*) FROM movies WHERE {condition} AND tmdb_episode IS NOT NULL");
    let season = format!(
        "SELECT tmdb_season FROM movies WHERE {condition} AND tmdb_season IS NOT NULL \
         ORDER BY id LIMIT 1"
    );
    Ok(MatchedSeason {
        episodes: query_scalar(conn, &count, &params)?,
        season: query_map(conn, &season, &params, |row| row.get(0))?
            .into_iter()
            .next(),
    })
}

/// A row of `scraper_plugins`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScraperPlugin {
    /// Unique name.
    pub name: String,
    /// Installed version.
    pub version: String,
    /// Display name.
    pub label: String,
    /// Description.
    pub description: String,
    /// JSON array as stored.
    pub supported_media_types: String,
    /// Entry file.
    pub entrypoint: String,
    /// Entry class.
    pub class_name: String,
    /// Where it is installed.
    pub installed_path: String,
    /// Whether libraries may use it.
    pub enabled: bool,
    /// Whether it ships with the application.
    pub builtin: bool,
    /// Whether a built-in was hidden from Settings.
    pub deleted: bool,
    /// The last error.
    pub error: String,
    /// Install time.
    pub installed_at: Option<String>,
    /// Last change.
    pub updated_at: Option<String>,
}

fn plugins(
    conn: &Connection,
    condition: &str,
    params: &[Param],
) -> Result<Vec<ScraperPlugin>, QueryError> {
    let sql = format!(
        "SELECT name, version, label, COALESCE(description, ''), \
         COALESCE(supported_media_types, ''), entrypoint, class_name, installed_path, \
         COALESCE(enabled, 0) != 0, COALESCE(builtin, 0) != 0, COALESCE(deleted, 0) != 0, \
         COALESCE(error, ''), installed_at, updated_at FROM scraper_plugins {condition}"
    );
    Ok(query_map(conn, &sql, params, |row| {
        Ok(ScraperPlugin {
            name: row.get(0)?,
            version: row.get(1)?,
            label: row.get(2)?,
            description: row.get(3)?,
            supported_media_types: row.get(4)?,
            entrypoint: row.get(5)?,
            class_name: row.get(6)?,
            installed_path: row.get(7)?,
            enabled: row.get(8)?,
            builtin: row.get(9)?,
            deleted: row.get(10)?,
            error: row.get(11)?,
            installed_at: row.get(12)?,
            updated_at: row.get(13)?,
        })
    })?)
}

/// Every plugin including hidden built-ins, built-ins first (`scraper_plugins.py:319`,
/// `:331`, `:345`; the caller filters).
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn scraper_plugins(conn: &Connection) -> Result<Vec<ScraperPlugin>, QueryError> {
    plugins(conn, "ORDER BY builtin DESC, name", &[])
}

/// One plugin, including a hidden built-in (`scraper_plugins.py:373`, `:448`).
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn scraper_plugin(conn: &Connection, name: &str) -> Result<Option<ScraperPlugin>, QueryError> {
    let rows = plugins(conn, "WHERE name=?", &[Param::text(name)])?;
    Ok(rows.into_iter().next())
}
