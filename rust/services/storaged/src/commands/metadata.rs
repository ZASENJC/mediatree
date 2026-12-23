//! `metadata.*`: writes of scraped data (`scanner.py:301-499`, `:731`, `:985-1010`).
//!
//! Every statement names one library and matches the folder literally, so a `%` or `_`
//! in a directory name cannot widen the write (DIFF-073, DIFF-079).

use rusqlite::types::Value as SqlValue;
use rusqlite::Transaction;
use serde_json::{json, Map, Value as Json};
use storage_api::args::{
    ApplyMovie, ApplyScraped, ClearReason, ClearScraped, JavdbCache, MarkPendingReview,
};
use storage_api::{ErrorCode, StoragedError};

use super::json::{dumps, falsy, sql_value};
use super::user_state::has_chosen_cover;
use super::{episodes, invalid, main_subtree, optional, run, subtree, Context, Outcome, MAIN_ONLY};
use crate::error::sqlite_error;

/// Columns whose Python default is `''`.
const TEXT_COLUMNS: [&str; 19] = [
    "title",
    "original_title",
    "overview",
    "actress",
    "release_date",
    "javdb_url",
    "javdb_thumbnails",
    "cover_remote",
    "tmdb_type",
    "episode_title",
    "episode_still",
    "source_id",
    "bangumi_id",
    "javdb_id",
    "genre",
    "keywords",
    "tagline",
    "status",
    "content_rating",
];

/// Columns bound as they are, `None` meaning "nothing scraped".
const NUMBER_COLUMNS: [&str; 6] = [
    "duration",
    "javdb_score",
    "javdb_likes",
    "tmdb_id",
    "tmdb_season",
    "tmdb_episode",
];

/// Set by a full overwrite because the scraped dict has no value for them.
const REPLACE_RESETS: [&str; 3] = ["episode_overview", "episode_still_local", "cover_local"];

/// The stored source that owns an identifier, as a predicate on the row before the write.
const SOURCE_IDENTIFIERS: [(&str, &str, Family); 4] = [
    ("tmdb_id", "scraper_source LIKE 'tmdb%'", Family::Tmdb),
    ("bangumi_id", "scraper_source='bangumi'", Family::Bangumi),
    (
        "javdb_id",
        "scraper_source IN ('javdatabase','javdb')",
        Family::Javdb,
    ),
    (
        "javdb_url",
        "scraper_source IN ('javdatabase','javdb')",
        Family::Javdb,
    ),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Family {
    Tmdb,
    Bangumi,
    Javdb,
    Other,
}

impl Family {
    fn of(source: &str) -> Option<Self> {
        match source {
            "" => None,
            "bangumi" => Some(Family::Bangumi),
            "javdatabase" | "javdb" => Some(Family::Javdb),
            _ if source.starts_with("tmdb") => Some(Family::Tmdb),
            _ => Some(Family::Other),
        }
    }
}

struct Column {
    name: &'static str,
    /// The value that means "nothing scraped", besides NULL.
    empty: Option<&'static str>,
    value: SqlValue,
}

/// `metadata.apply_scraped`.
pub fn apply_scraped(
    tx: &Transaction<'_>,
    args: &ApplyScraped,
    ctx: Context<'_>,
) -> Result<Outcome, StoragedError> {
    ctx.check_root(&args.media_root)?;
    let main_subtree = main_subtree();
    let folder = subtree(&args.folder_levels, &args.media_root);
    let movie_ids: Vec<i64> = {
        let mut statement = tx
            .prepare_cached(&format!(
                "SELECT id FROM movies WHERE {main_subtree} ORDER BY id"
            ))
            .map_err(sqlite_error)?;
        let rows = statement
            .query_map(folder.each_ref(), |row| row.get(0))
            .map_err(sqlite_error)?;
        rows.collect::<Result<_, _>>().map_err(sqlite_error)?
    };
    let columns = scraped_columns(&args.fields, args.provided_only)?;
    let (assignments, mut values) =
        assignments(&args.fields, columns, args.replace, args.provided_only);
    values.extend(folder.map(SqlValue::Text));
    let updated = run(
        tx,
        &format!("UPDATE movies SET {assignments} WHERE {main_subtree}"),
        rusqlite::params_from_iter(values),
    )?;
    store_javdb_cache(tx, args.javdb_cache.as_ref())?;
    Ok(Outcome::new(
        json!({ "updated": updated, "movie_ids": movie_ids }),
        updated,
    ))
}

/// `metadata.apply_movie`: only the selected movie changes (DIFF-072).
pub fn apply_movie(
    tx: &Transaction<'_>,
    args: &ApplyMovie,
    ctx: Context<'_>,
) -> Result<Outcome, StoragedError> {
    ctx.check_root(&args.media_root)?;
    let movie: Option<(Option<String>, Option<String>)> = optional(tx.query_row(
        "SELECT media_root, content_role FROM movies WHERE id=?",
        [args.movie_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ))?;
    let Some((media_root, role)) = movie else {
        return Err(StoragedError::new(ErrorCode::NotFound, "Movie not found"));
    };
    if media_root.as_deref() != Some(args.media_root.as_str()) {
        return Err(StoragedError::new(
            ErrorCode::Conflict,
            format!("movie {} moved to another library", args.movie_id),
        ));
    }
    if role.as_deref() == Some("special") {
        return Err(invalid("Special content does not support scraping"));
    }
    let columns = scraped_columns(&args.fields, false)?;
    let (assignments, mut values) = assignments(&args.fields, columns, args.replace, false);
    values.push(SqlValue::Integer(args.movie_id));
    let updated = run(
        tx,
        &format!("UPDATE movies SET {assignments} WHERE id=?"),
        rusqlite::params_from_iter(values),
    )?;
    if let Some(episode) = &args.episode {
        episodes::write(tx, args.movie_id, episode)?;
    }
    if let Some(review) = &args.review {
        run(
            tx,
            "UPDATE movies SET pending_review=?, review_candidates=? WHERE id=?",
            rusqlite::params![review.is_some(), review, args.movie_id],
        )?;
    }
    store_javdb_cache(tx, args.javdb_cache.as_ref())?;
    Ok(Outcome::new(
        json!({ "updated": updated, "movie_ids": [args.movie_id] }),
        updated,
    ))
}

/// `javdb.py:_set_cache`.
fn store_javdb_cache(
    tx: &Transaction<'_>,
    cache: Option<&JavdbCache>,
) -> Result<(), StoragedError> {
    let Some(JavdbCache { code, data }) = cache else {
        return Ok(());
    };
    if code.is_empty() {
        return Err(invalid("`javdb_cache.code` is required"));
    }
    if data.is_empty() {
        run(tx, "DELETE FROM javdb_cache WHERE code=?", [code])?;
        return Ok(());
    }
    run(
        tx,
        "INSERT OR REPLACE INTO javdb_cache (code, data, fetched_at) \
         VALUES (?, ?, datetime('now'))",
        [code, &dumps(&Json::Object(data.clone()))],
    )?;
    Ok(())
}

/// The values of `_apply_scraped_data`'s `fields` dict.
fn scraped_columns(
    fields: &Map<String, Json>,
    provided_only: bool,
) -> Result<Vec<Column>, StoragedError> {
    let mut columns = Vec::with_capacity(TEXT_COLUMNS.len() + NUMBER_COLUMNS.len() + 6);
    let wanted = |keys: &[&str]| !provided_only || keys.iter().any(|key| fields.contains_key(*key));
    for name in TEXT_COLUMNS {
        if wanted(&[name]) {
            columns.push(text(name, first_truthy(fields, &[name]))?);
        }
    }
    for (name, keys) in [
        ("fanart_local", ["backdrop_url", "fanart_local"]),
        ("scraper_source", ["scraper_source", "source"]),
    ] {
        if wanted(&keys) {
            columns.push(text(name, first_truthy(fields, &keys))?);
        }
    }
    if wanted(&["studios"]) {
        let studios = match first_truthy(fields, &["studios"]) {
            Some(Json::Array(names)) => Some(Json::String(join_names(names)?)),
            other => other.cloned(),
        };
        columns.push(text("studios", studios.as_ref())?);
    }
    if wanted(&["scraper_raw", "_raw"]) {
        let raw = first_truthy(fields, &["scraper_raw"])
            .cloned()
            .or_else(|| first_truthy(fields, &["_raw"]).map(|raw| Json::String(dumps(raw))));
        columns.push(text("scraper_raw", raw.as_ref())?);
    }
    for name in NUMBER_COLUMNS {
        if wanted(&[name]) {
            columns.push(Column {
                name,
                empty: None,
                value: sql_value(name, fields.get(name).unwrap_or(&Json::Null))?,
            });
        }
    }
    for (name, key) in [("\"cast\"", "cast"), ("crew", "crew")] {
        if wanted(&[key]) {
            let encoded = match first_truthy(fields, &[key]) {
                None => "[]".to_owned(),
                Some(Json::String(stored)) if provided_only => stored.clone(),
                Some(people) => dumps(people),
            };
            columns.push(Column {
                name,
                empty: Some("[]"),
                value: SqlValue::Text(encoded),
            });
        }
    }
    Ok(columns)
}

fn text(name: &'static str, value: Option<&Json>) -> Result<Column, StoragedError> {
    Ok(Column {
        name,
        empty: Some(""),
        value: match value {
            Some(value) => sql_value(name, value)?,
            None => SqlValue::Text(String::new()),
        },
    })
}

fn first_truthy<'a>(fields: &'a Map<String, Json>, keys: &[&str]) -> Option<&'a Json> {
    keys.iter()
        .filter_map(|key| fields.get(*key))
        .find(|value| !falsy(value))
}

fn join_names(names: &[Json]) -> Result<String, StoragedError> {
    let names: Option<Vec<&str>> = names.iter().map(Json::as_str).collect();
    names
        .map(|names| names.join(", "))
        .ok_or_else(|| invalid("`studios` must contain only strings"))
}

/// The `SET` list and its values.
fn assignments(
    fields: &Map<String, Json>,
    columns: Vec<Column>,
    replace: bool,
    provided_only: bool,
) -> (String, Vec<SqlValue>) {
    let new_family = first_truthy(fields, &["scraper_source", "source"])
        .and_then(Json::as_str)
        .and_then(Family::of);
    let mut parts = Vec::with_capacity(columns.len() + 4);
    let mut values = Vec::with_capacity(columns.len() + 4);
    for column in columns {
        let name = column.name;
        let new = match column.empty {
            Some(empty) => format!("NULLIF(?, '{empty}')"),
            None => "?".to_owned(),
        };
        parts.push(if replace {
            format!("{name}={new}")
        } else if name == "cover_remote" {
            // The address goes with the picture, and a merge keeps the one the user has chosen.
            let chosen = has_chosen_cover();
            format!("{name}=CASE WHEN {chosen} THEN {name} ELSE COALESCE({new}, {name}) END")
        } else {
            format!("{name}=COALESCE({new}, {})", kept(name, new_family))
        });
        values.push(column.value);
    }
    if replace && !provided_only {
        parts.extend(REPLACE_RESETS.map(|name| format!("{name}=NULL")));
    } else if replace && fields.contains_key("cover_remote") {
        parts.push("cover_local=NULL".to_owned());
    }
    parts.push("updated_at=datetime('now')".to_owned());
    (parts.join(", "), values)
}

/// What a merge keeps when nothing was scraped. An identifier of the row's previous
/// source is dropped once another source took over, or it would open the old match
/// (DIFF-077).
fn kept(name: &str, new_family: Option<Family>) -> String {
    let stale = SOURCE_IDENTIFIERS.iter().find(|(column, _, family)| {
        *column == name && new_family.is_some_and(|new| new != *family)
    });
    match stale {
        Some((_, owned_by_old, _)) => format!("CASE WHEN {owned_by_old} THEN NULL ELSE {name} END"),
        None => name.to_owned(),
    }
}

/// `metadata.mark_pending_review`: one exact folder, without touching `updated_at`.
pub fn mark_pending_review(
    tx: &Transaction<'_>,
    args: &MarkPendingReview,
    ctx: Context<'_>,
) -> Result<Outcome, StoragedError> {
    ctx.check_root(&args.media_root)?;
    let updated = run(
        tx,
        &format!(
            "UPDATE movies SET pending_review=1, review_candidates=? \
             WHERE folder_levels=? AND media_root=? AND {MAIN_ONLY}"
        ),
        [&args.review_json, &args.folder_levels, &args.media_root],
    )?;
    Ok(Outcome::updated(updated))
}

/// Everything a source supplied, except the pictures: some of those the user has chosen.
pub(super) const FORGET_SCRAPED: &str = "title=NULL, actress=NULL, release_date=NULL, \
     duration=NULL, javdb_url=NULL, javdb_score=NULL, javdb_likes=NULL, javdb_thumbnails=NULL, \
     tmdb_id=NULL, tmdb_type=NULL, tmdb_season=NULL, tmdb_episode=NULL, \
     scraper_source=NULL, source_id=NULL, bangumi_id=NULL, javdb_id=NULL, \
     original_title=NULL, overview=NULL, scraper_raw=NULL, \
     episode_title=NULL, episode_overview=NULL, episode_still=NULL, episode_still_local=NULL, \
     genre=NULL, keywords=NULL, studios=NULL, tagline=NULL, status=NULL, content_rating=NULL, \
     \"cast\"='[]', crew='[]'";

/// `metadata.clear_scraped`: watch progress and tags live in other tables and stay.
pub fn clear_scraped(
    tx: &Transaction<'_>,
    args: &ClearScraped,
    ctx: Context<'_>,
) -> Result<Outcome, StoragedError> {
    ctx.check_root(&args.media_root)?;
    let review = match args.reason {
        ClearReason::ExplicitClear => "",
        ClearReason::ScraperDisabled => "pending_review=0, review_candidates=NULL, ",
    };
    let updated = run(
        tx,
        &format!(
            "UPDATE movies SET cover_local=NULL, cover_remote=NULL, fanart_local=NULL, \
             {FORGET_SCRAPED}, {review}updated_at=datetime('now') \
             WHERE media_root=? AND {MAIN_ONLY}"
        ),
        [&args.media_root],
    )?;
    Ok(Outcome::updated(updated))
}
