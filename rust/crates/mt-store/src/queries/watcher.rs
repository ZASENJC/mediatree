//! What the watcher module reads (`watcher.py:24-54`).

use rusqlite::Connection;

use crate::queries::{query_map, QueryError};

/// A registered library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredLibrary {
    /// The media root as stored.
    pub media_root: String,
    /// Whether automatic scans are on.
    pub enabled: bool,
}

/// Every registered library. An empty list means the setup wizard has not run yet.
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn registered_libraries(conn: &Connection) -> Result<Vec<RegisteredLibrary>, QueryError> {
    Ok(query_map(
        conn,
        "SELECT media_root, COALESCE(enabled, 1) = 1 FROM library_settings ORDER BY media_root",
        &[],
        |row| {
            Ok(RegisteredLibrary {
                media_root: row.get(0)?,
                enabled: row.get(1)?,
            })
        },
    )?)
}
