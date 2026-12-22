//! What the playback and probe modules read (`routers/media.py:48-73`, `:103-123`).

use rusqlite::Connection;

use crate::pyjson::Value;
use crate::queries::{get_movie_detail, QueryError};

/// One playable file.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaybackSource {
    /// Absolute path of the video.
    pub path: String,
    /// `main` or `special`.
    pub content_role: String,
    /// `movie`, `tv` or unset.
    pub tmdb_type: Option<String>,
    /// Scraped episode number.
    pub tmdb_episode: Option<i64>,
    /// Episode number read from the file name.
    pub episode_number: Option<i64>,
    /// The audio tracks found next to the file during the scan, in their stored shape.
    pub external_audio_tracks: Vec<Value>,
}

/// The file behind a movie id.
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn playback_source(
    conn: &Connection,
    movie_id: i64,
) -> Result<Option<PlaybackSource>, QueryError> {
    let Some(movie) = get_movie_detail(conn, movie_id)? else {
        return Ok(None);
    };
    let text = |key: &str| movie.text(key).map(str::to_owned);
    Ok(Some(PlaybackSource {
        path: text("path").unwrap_or_default(),
        content_role: text("content_role")
            .filter(|role| !role.is_empty())
            .unwrap_or_else(|| "main".to_owned()),
        tmdb_type: text("tmdb_type"),
        tmdb_episode: movie.integer("tmdb_episode"),
        episode_number: movie.integer("episode_number"),
        external_audio_tracks: match movie.get("external_audio_tracks") {
            Some(Value::Array(tracks)) => tracks.clone(),
            _ => Vec::new(),
        },
    }))
}
