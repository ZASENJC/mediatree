//! What the artwork module reads (`routers/media.py:76-180`, `main.py:640-760`).

use rusqlite::Connection;

use crate::pyjson::Value;
use crate::queries::{get_movie_detail, QueryError};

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
