//! `/api/folder-backdrops`'s lookup (`backend/app/main.py:946-975`).
//!
//! The route itself belongs to E1 (catalog), but the three SQL statements behind
//! it are catalog reads, so they belong here with the rest of the typed queries —
//! and one of them carries an approved fix.
//!
//! Python's lookup is a three-step fallback:
//!
//! 1. exact `folder_levels` match with a non-null `tmdb_id`;
//! 2. prefix `LIKE '<path>/%'` match with a non-null `tmdb_id`;
//! 3. anything at all for the path, to parse a `[tmdbid=NNN]` marker out of the
//!    folder name.
//!
//! **DIFF-020 (approved)** adds `COALESCE(content_role, 'main') != 'special'` to
//! all three. Without it a folder that contains *only* specials (`Show/sp`) makes
//! step 3 return the **special's** `tmdb_id` (B6 measured `tmdb_id=999`), so the
//! folder page showed the bonus feature's TMDB artwork. Steps 1 and 2 also needed
//! the filter: a special row can carry a `tmdb_id` and would win the `LIMIT 1`.

use rusqlite::Connection;

use crate::queries::{query_map, Param, QueryError};
use crate::sql::MAIN_CONTENT_WHERE;

/// The first match for a folder, already filtered like DIFF-020 requires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderBackdropLookup {
    /// `movies.tmdb_id`, when the row had one.
    pub tmdb_id: Option<i64>,
    /// `movies.tmdb_type`, `None` when the column was null.
    pub tmdb_type: Option<String>,
    /// `movies.folder_levels` of the matched row.
    pub folder_levels: Option<String>,
}

/// `main.py:955-975` with DIFF-020 applied.
///
/// Returns `None` when the folder has no main-content rows at all, which the
/// route turns into `{"backdrops": [], "logos": []}`.
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn find_folder_backdrop(
    conn: &Connection,
    path: &str,
    media_root: &str,
) -> Result<Option<FolderBackdropLookup>, QueryError> {
    if path.is_empty() {
        return Ok(None);
    }
    let mr_where = if media_root.is_empty() {
        ""
    } else {
        " AND media_root=?"
    };
    let mut mr_params: Vec<Param> = Vec::new();
    if !media_root.is_empty() {
        mr_params.push(Param::text(media_root));
    }

    // Step 1 and 2: an explicit tmdb_id wins, exact path first.
    for like in [false, true] {
        let mut params = Vec::new();
        let path_clause = if like {
            params.push(Param::text(format!("{}/%", crate::sql::escape_like(path))));
            "folder_levels LIKE ? ESCAPE '\\'"
        } else {
            params.push(Param::text(path));
            "folder_levels=?"
        };
        params.extend(mr_params.iter().cloned());
        let sql = format!(
            "SELECT tmdb_id, tmdb_type, folder_levels FROM movies \
             WHERE {path_clause}{mr_where} AND tmdb_id IS NOT NULL AND {MAIN_CONTENT_WHERE} \
             LIMIT 1"
        );
        let found = query_map(conn, &sql, &params, |row| {
            Ok(FolderBackdropLookup {
                tmdb_id: row.get::<_, Option<i64>>(0)?,
                tmdb_type: row.get::<_, Option<String>>(1)?,
                folder_levels: row.get::<_, Option<String>>(2)?,
            })
        })?;
        if let Some(mut found) = found.into_iter().next() {
            if found.tmdb_id.is_some() {
                if found.tmdb_type.is_none() {
                    found.tmdb_type = Some("movie".to_owned());
                }
                return Ok(Some(found));
            }
        }
    }

    // Step 3: any main-content row for the path, so `[tmdbid=NNN]` can be parsed
    // out of the folder name.
    let mut params = vec![
        Param::text(path),
        Param::text(format!("{}/%", crate::sql::escape_like(path))),
    ];
    params.extend(mr_params.iter().cloned());
    let sql = format!(
        "SELECT tmdb_id, tmdb_type, folder_levels FROM movies \
         WHERE (folder_levels=? OR folder_levels LIKE ? ESCAPE '\\'){mr_where} AND {MAIN_CONTENT_WHERE} \
         LIMIT 1"
    );
    let found = query_map(conn, &sql, &params, |row| {
        Ok(FolderBackdropLookup {
            tmdb_id: row.get::<_, Option<i64>>(0)?,
            tmdb_type: row.get::<_, Option<String>>(1)?,
            folder_levels: row.get::<_, Option<String>>(2)?,
        })
    })?;
    Ok(found.into_iter().next())
}

/// `main.py:969-973` — parses `[tmdbid=NNN]` (and `[tmdbtype=tv]`) out of a
/// folder name.
///
/// Case-insensitive, and the id must be digits. The marker lives in the *folder
/// name*, so this is the fallback when a user organised files by TMDB id without
/// scraping.
#[must_use]
pub fn parse_tmdb_marker(folder_levels: &str) -> Option<(i64, String)> {
    let lower = folder_levels.to_lowercase();
    let id = parse_marker_number(&lower, "[tmdbid=")?;
    let tmdb_type = if lower.contains("[tmdbtype=tv]") {
        "tv"
    } else {
        "movie"
    };
    Some((id, tmdb_type.to_owned()))
}

fn parse_marker_number(haystack: &str, needle: &str) -> Option<i64> {
    let start = haystack.find(needle)? + needle.len();
    let rest = &haystack[start..];
    let end = rest.find(']')?;
    let digits = &rest[..end];
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tmdb_marker_is_case_insensitive() {
        assert_eq!(
            parse_tmdb_marker("Some Movie [TMDBID=12345]"),
            Some((12345, "movie".to_owned()))
        );
        assert_eq!(
            parse_tmdb_marker("Some Show [tmdbid=99][tmdbtype=tv]"),
            Some((99, "tv".to_owned()))
        );
        assert_eq!(
            parse_tmdb_marker("Some Show [TmdbType=TV][tmdbId=7]"),
            Some((7, "tv".to_owned()))
        );
    }

    #[test]
    fn missing_or_malformed_markers_are_none() {
        assert_eq!(parse_tmdb_marker("no marker"), None);
        assert_eq!(parse_tmdb_marker("[tmdbid=]"), None);
        assert_eq!(parse_tmdb_marker("[tmdbid=abc]"), None);
        assert_eq!(parse_tmdb_marker("[tmdbid=12"), None);
        assert_eq!(parse_tmdb_marker(""), None);
    }

    #[test]
    fn a_negative_marker_is_rejected() {
        // Python's `\d+` cannot match a leading `-`, so neither can this.
        assert_eq!(parse_tmdb_marker("[tmdbid=-5]"), None);
    }
}
