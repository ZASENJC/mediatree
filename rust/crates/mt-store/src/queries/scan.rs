//! What the scan module reads (`scanner.py`, `main.py:78-112`).

use rusqlite::Connection;

use crate::queries::{query_map, Param, QueryError};

/// A file the catalog knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownFile {
    /// `movies.id`.
    pub id: i64,
    /// Absolute path as stored.
    pub path: String,
}

/// Every known file of one library, specials included, for the cleanup comparison
/// (`scanner.py:865`).
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn known_files(conn: &Connection, media_root: &str) -> Result<Vec<KnownFile>, QueryError> {
    Ok(query_map(
        conn,
        "SELECT id, path FROM movies WHERE media_root=? ORDER BY id",
        &[Param::text(media_root)],
        |row| {
            Ok(KnownFile {
                id: row.get(0)?,
                path: row.get(1)?,
            })
        },
    )?)
}
