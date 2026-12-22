//! What the subtitles module reads (`routers/subtitles.py`).

use rusqlite::Connection;

use crate::queries::{get_movie_detail, QueryError};

/// The video whose subtitles are requested.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleSource {
    /// Absolute path of the video.
    pub path: String,
    /// Title for the external player's playlist; empty when unknown.
    pub title: String,
    /// The code, used when there is no title.
    pub code: String,
}

/// The file behind a movie id.
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn subtitle_source(
    conn: &Connection,
    movie_id: i64,
) -> Result<Option<SubtitleSource>, QueryError> {
    let movie = get_movie_detail(conn, movie_id)?;
    Ok(movie.map(|movie| {
        let text = |key: &str| movie.text(key).unwrap_or_default().to_owned();
        SubtitleSource {
            path: text("path"),
            title: text("title"),
            code: text("code"),
        }
    }))
}
