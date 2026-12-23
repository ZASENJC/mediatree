//! What the scan module reads (`scanner.py`, `main.py:78-112`).

use std::collections::HashSet;

use rusqlite::Connection;

use crate::pyjson::Value;
use crate::pyjson_parse::parse_json;
use crate::queries::{query_map, Param, QueryError};

/// A file the catalog knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownFile {
    /// `movies.id`.
    pub id: i64,
    /// Absolute path as stored.
    pub path: String,
}

/// The movies of any library that have progress, tags (favorites are one) or categories.
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn movies_in_use(conn: &Connection) -> Result<HashSet<i64>, QueryError> {
    let sql = "SELECT CAST(item_id AS INTEGER) FROM user_data WHERE playback_position_ticks!=0 \
                 OR play_count!=0 OR is_favorite!=0 OR played!=0 \
               UNION SELECT movie_id FROM tags";
    let mut ids: HashSet<i64> = query_map(conn, sql, &[], |row| row.get(0))?
        .into_iter()
        .collect();
    // Read-only connections must not use `json_each`.
    let sql = "SELECT movie_ids FROM categories WHERE movie_ids IS NOT NULL";
    for members in query_map(conn, sql, &[], |row| row.get::<_, String>(0))? {
        let Ok(Value::Array(members)) = parse_json(&members) else {
            continue;
        };
        ids.extend(members.iter().filter_map(|member| match member {
            Value::Int(id) => Some(*id),
            Value::String(id) => id.parse().ok(),
            _ => None,
        }));
    }
    Ok(ids)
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
