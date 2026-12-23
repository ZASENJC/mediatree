//! Small shared helpers for the detail/progress path.

use rusqlite::Connection;

use crate::pyjson::Value;
use crate::queries::{placeholders, query_map, Param, QueryError, TICKS_PER_SECOND, WEB_USER_ID};
use crate::row::Row;
use crate::sql::duration_seconds_for_progress;

/// `database.py:370-395` for a single row, used by `get_movie_detail`.
///
/// Adds `playback_position` and `progress_percent`, and re-adds `"watched"` to
/// `tags` when `played = 1` — which is why removing the `watched` tag does not
/// make a movie un-watched (DIFF-018).
///
/// # Errors
///
/// Propagates SQLite failures.
pub(crate) fn attach_progress_single(conn: &Connection, movie: &mut Row) -> Result<(), QueryError> {
    let Some(id) = movie.id() else {
        return Ok(());
    };
    let sql = format!(
        "SELECT item_id, playback_position_ticks, played FROM user_data WHERE user_id=? AND item_id IN ({})",
        placeholders(1)
    );
    let rows = query_map(
        conn,
        &sql,
        &[Param::text(WEB_USER_ID), Param::text(id.to_string())],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)? != 0,
            ))
        },
    )?;
    let (ticks, played) = rows
        .into_iter()
        .next()
        .map(|(_, ticks, played)| (ticks, played))
        .unwrap_or((0, false));
    #[allow(clippy::cast_precision_loss)]
    let position_seconds = ticks as f64 / TICKS_PER_SECOND as f64;
    let duration =
        duration_seconds_for_progress(movie.real("duration").unwrap_or(0.0), position_seconds);
    let mut percent = 0_i64;
    if duration > 0.0 && position_seconds > 0.0 {
        percent =
            crate::sql::python_round_to_i64((position_seconds / duration) * 100.0).clamp(0, 100);
    }
    movie.set("playback_position", Value::Float(position_seconds));
    movie.set("progress_percent", Value::Int(percent));
    if played {
        let already_watched = matches!(
            movie.get("tags"),
            Some(Value::Array(items))
                if items.iter().any(|item| item.as_str() == Some("watched"))
        );
        if !already_watched {
            let mut tags = match movie.get("tags").cloned() {
                Some(Value::Array(items)) => items,
                _ => Vec::new(),
            };
            tags.push(Value::String("watched".to_owned()));
            movie.set("tags", Value::Array(tags));
        }
    }
    Ok(())
}

/// Decodes a JSON TEXT column, returning `None` when it is absent or invalid.
///
/// Mirrors Python's `except (json.JSONDecodeError, TypeError): pass`.
#[allow(dead_code)]
pub(crate) fn decode_json_swallow(movie: &Row, key: &str) -> Option<Value> {
    let raw = movie.text(key)?;
    if raw.is_empty() {
        return None;
    }
    crate::pyjson_parse::parse_json(raw).ok()
}
