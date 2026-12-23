//! What the artwork module reads (`routers/media.py:76-180`, `main.py:640-760`).

use std::collections::BTreeMap;

use rusqlite::Connection;

use crate::pyjson::Value;
use crate::queries::{get_movie_detail, query_scalar, Param, QueryError};

/// Everything the image routes choose from for one movie.
#[derive(Debug, Clone, PartialEq)]
pub struct ArtworkSource {
    /// Absolute path of the video.
    pub path: String,
    /// The library it belongs to.
    pub media_root: String,
    /// Its folder.
    pub folder_levels: String,
    /// `main` or `special`.
    pub content_role: String,
    /// A cached cover key or a local file path.
    pub cover_local: Option<String>,
    /// The scraped cover URL.
    pub cover_remote: Option<String>,
    /// The scraped still: a URL or a path.
    pub episode_still: Option<String>,
    /// The cached still.
    pub episode_still_local: Option<String>,
    /// Preview image URLs.
    pub thumbnails: Vec<String>,
    /// TMDB id.
    pub tmdb_id: Option<i64>,
    /// `movie`, `tv` or unset.
    pub tmdb_type: Option<String>,
    /// Scraped episode number.
    pub tmdb_episode: Option<i64>,
    /// Episode number read from the file name.
    pub episode_number: Option<i64>,
}

/// The images of a movie, after the same decoration the detail page gets.
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn artwork_source(
    conn: &Connection,
    movie_id: i64,
) -> Result<Option<ArtworkSource>, QueryError> {
    let Some(movie) = get_movie_detail(conn, movie_id)? else {
        return Ok(None);
    };
    let text = |key: &str| {
        movie
            .text(key)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    Ok(Some(ArtworkSource {
        path: text("path").unwrap_or_default(),
        media_root: text("media_root").unwrap_or_default(),
        folder_levels: text("folder_levels").unwrap_or_default(),
        content_role: text("content_role").unwrap_or_else(|| "main".to_owned()),
        cover_local: text("cover_local"),
        cover_remote: text("cover_remote"),
        episode_still: text("episode_still"),
        episode_still_local: text("episode_still_local"),
        thumbnails: match movie.get("javdb_thumbnails") {
            Some(Value::Array(urls)) => urls
                .iter()
                .filter_map(|url| url.as_str().map(str::to_owned))
                .collect(),
            _ => Vec::new(),
        },
        tmdb_id: movie.integer("tmdb_id"),
        tmdb_type: text("tmdb_type"),
        tmdb_episode: movie.integer("tmdb_episode"),
        episode_number: movie.integer("episode_number"),
    }))
}

/// The columns of one movie that keep an image file alive. Empty strings read as `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(missing_docs)]
pub struct ArtworkReference<'row> {
    /// Absolute path of the video; the names of its generated stills derive from it.
    pub path: &'row str,
    pub cover_local: Option<&'row str>,
    pub cover_remote: Option<&'row str>,
    pub fanart_local: Option<&'row str>,
    /// An address, or the path of a local picture.
    pub episode_still: Option<&'row str>,
    pub episode_still_local: Option<&'row str>,
}

/// Hands every movie, specials included, to `visit` without collecting them.
///
/// # Errors
///
/// Propagates SQLite failures; `visit` has then seen only part of the library.
pub fn artwork_references(
    conn: &Connection,
    mut visit: impl FnMut(ArtworkReference<'_>),
) -> Result<(), QueryError> {
    let mut statement = conn.prepare(
        "SELECT path, cover_local, cover_remote, fanart_local, episode_still, episode_still_local
         FROM movies",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let text = |index: usize| -> Result<Option<&str>, rusqlite::Error> {
            let value = row.get_ref(index)?.as_str_or_null()?;
            Ok(value.filter(|value| !value.is_empty()))
        };
        visit(ArtworkReference {
            path: text(0)?.unwrap_or_default(),
            cover_local: text(1)?,
            cover_remote: text(2)?,
            fanart_local: text(3)?,
            episode_still: text(4)?,
            episode_still_local: text(5)?,
        });
    }
    Ok(())
}

/// The movies of a library that only have the address of a cover, by that address.
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn missing_covers(
    conn: &Connection,
    media_root: &str,
) -> Result<BTreeMap<String, Vec<i64>>, QueryError> {
    let mut statement = conn.prepare(
        "SELECT cover_remote, id FROM movies \
         WHERE media_root=? AND COALESCE(cover_local, '')='' AND cover_remote LIKE 'http%' \
         ORDER BY id",
    )?;
    let mut covers: BTreeMap<_, Vec<_>> = BTreeMap::new();
    let mut rows = statement.query([media_root])?;
    while let Some(row) = rows.next()? {
        covers.entry(row.get(0)?).or_default().push(row.get(1)?);
    }
    Ok(covers)
}

/// Whether a movie of `media_root` has `path` recorded as one of its images.
///
/// Only absolute paths count, compared as text. The caller still has to open the file
/// through `mt-fs`: a recorded path proves nothing about where it leads.
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn is_registered_image(
    conn: &Connection,
    media_root: &str,
    path: &str,
) -> Result<bool, QueryError> {
    if !path.starts_with('/') {
        return Ok(false);
    }
    let sql = "SELECT EXISTS (SELECT 1 FROM movies WHERE media_root=? \
               AND ? IN (cover_local, fanart_local, episode_still, episode_still_local))";
    let found: i64 = query_scalar(conn, sql, &[Param::text(media_root), Param::text(path)])?;
    Ok(found != 0)
}
