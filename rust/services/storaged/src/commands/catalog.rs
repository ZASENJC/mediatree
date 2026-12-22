//! `catalog.*` writes on movies, tags, categories and the review queue
//! (`database.py:1118-1220`, `:1480-1500`, `scanner.py:1730-1775`, `main.py:741-760`).
//!
//! Whether extras are included is fixed per command, never chosen by the caller.

use mt_store::sql::folder_descendant_like;
use rusqlite::types::Value as SqlValue;
use rusqlite::Transaction;
use serde::Deserialize;
use serde_json::{json, Map, Value as Json};
use storage_api::StoragedError;

use super::json::{falsy, sql_value, to_python};
use super::user_state::clear_watched;
use super::{invalid, run, Context, Outcome, MAIN_ONLY, SUBTREE};
use crate::error::sqlite_error;

const WATCHED: &str = "watched";

/// `catalog.folder.edit` arguments.
#[derive(Debug, Clone, Deserialize)]
pub struct FolderEdit {
    /// The folder, matched literally together with its descendants.
    pub folder_levels: String,
    /// The library.
    pub media_root: String,
    /// `title`, `release_date`, `duration`; empty values are ignored.
    #[serde(default)]
    pub fields: Map<String, Json>,
}

/// `catalog.folder.delete` arguments.
#[derive(Debug, Clone, Deserialize)]
pub struct FolderDelete {
    /// The folder, matched literally together with its descendants.
    pub folder_levels: String,
    /// The library; must match the lease scope.
    pub media_root: String,
}

/// `catalog.folder.set_watched` arguments.
#[derive(Debug, Clone, Deserialize)]
pub struct FolderSetWatched {
    /// The folder, matched literally together with its descendants.
    pub folder_levels: String,
    /// The library; empty means every library.
    #[serde(default)]
    pub media_root: String,
    /// The tag to write.
    #[serde(default = "watched")]
    pub tag: String,
    /// Adds or removes it.
    #[serde(default = "yes")]
    pub add: bool,
}

fn watched() -> String {
    WATCHED.to_owned()
}

fn yes() -> bool {
    true
}

/// `catalog.folder_specials.set` arguments.
#[derive(Debug, Clone, Deserialize)]
pub struct FolderSpecialsSet {
    /// The library.
    pub media_root: String,
    /// The exact folder.
    pub folder_levels: String,
    /// Whether the folder shows its extras.
    #[serde(default)]
    pub show_specials: bool,
}

/// `catalog.movie.edit` arguments.
#[derive(Debug, Clone, Deserialize)]
pub struct MovieEdit {
    /// The movie.
    pub movie_id: i64,
    /// `title`, `code`, `actress`, `release_date`, `duration`; `null` stores NULL.
    #[serde(default)]
    pub fields: Map<String, Json>,
}

/// Arguments of the commands that only name a movie.
#[derive(Debug, Clone, Deserialize)]
pub struct MovieRef {
    /// The movie.
    pub movie_id: i64,
}

/// `catalog.tags.add` and `catalog.tags.remove` arguments.
#[derive(Debug, Clone, Deserialize)]
pub struct MovieTag {
    /// The movie.
    pub movie_id: i64,
    /// The tag.
    pub tag: String,
}

/// `catalog.categories.create` and `.update` arguments.
#[derive(Debug, Clone, Deserialize)]
pub struct CategorySave {
    /// An existing category; absent, `null` or 0 creates one.
    #[serde(default)]
    pub id: Option<i64>,
    /// The name.
    pub name: String,
    /// Stored as JSON text; absent means empty.
    #[serde(default = "no_movies")]
    pub movie_ids: Json,
}

fn no_movies() -> Json {
    json!([])
}

/// `catalog.categories.delete` arguments.
#[derive(Debug, Clone, Deserialize)]
pub struct CategoryRef {
    /// The category.
    pub id: i64,
}

/// `catalog.folder.edit`.
pub fn folder_edit(
    tx: &Transaction<'_>,
    args: &FolderEdit,
    ctx: Context<'_>,
) -> Result<Outcome, StoragedError> {
    ctx.check_root(&args.media_root)?;
    check_folder(&args.folder_levels)?;
    let (names, mut values) = edited_columns(
        &["title", "release_date", "duration"],
        &args.fields,
        |value| !falsy(value),
    )?;
    values.extend(subtree(&args.folder_levels, &args.media_root).map(SqlValue::Text));
    let updated = run(
        tx,
        &format!("UPDATE movies SET {names}, updated_at=datetime('now') WHERE {SUBTREE}"),
        rusqlite::params_from_iter(values),
    )?;
    Ok(Outcome::updated(updated))
}

fn edited_columns(
    allowed: &[&str],
    fields: &Map<String, Json>,
    wanted: impl Fn(&Json) -> bool,
) -> Result<(String, Vec<SqlValue>), StoragedError> {
    let mut names = Vec::new();
    let mut values = Vec::new();
    for name in allowed {
        if let Some(value) = fields.get(*name).filter(|value| wanted(value)) {
            names.push(format!("{name}=?"));
            values.push(sql_value(name, value)?);
        }
    }
    if names.is_empty() {
        return Err(invalid("No fields to update"));
    }
    Ok((names.join(", "), values))
}

fn check_folder(folder_levels: &str) -> Result<(), StoragedError> {
    if folder_levels.is_empty() {
        return Err(invalid("folder required"));
    }
    Ok(())
}

/// The three values [`SUBTREE`] binds.
fn subtree(folder_levels: &str, media_root: &str) -> [String; 3] {
    [
        folder_levels.to_owned(),
        folder_descendant_like(folder_levels),
        media_root.to_owned(),
    ]
}

/// `catalog.folder.delete`: extras included, and the folder name is literal, because a
/// `%` that matched a sibling folder would destroy its watch progress.
pub fn folder_delete(
    tx: &Transaction<'_>,
    args: &FolderDelete,
    ctx: Context<'_>,
) -> Result<Outcome, StoragedError> {
    ctx.check_root(&args.media_root)?;
    check_folder(&args.folder_levels)?;
    let matched = "(folder_levels=? OR folder_levels LIKE ? ESCAPE '\\') AND media_root=?";
    let values = subtree(&args.folder_levels, &args.media_root);
    run(
        tx,
        &format!("DELETE FROM tags WHERE movie_id IN (SELECT id FROM movies WHERE {matched})"),
        values.each_ref(),
    )?;
    let deleted = run(
        tx,
        &format!("DELETE FROM movies WHERE {matched}"),
        values.each_ref(),
    )?;
    Ok(Outcome::new(json!({ "deleted": deleted }), deleted))
}

/// `catalog.folder.set_watched`.
pub fn folder_set_watched(
    tx: &Transaction<'_>,
    args: &FolderSetWatched,
) -> Result<Outcome, StoragedError> {
    check_folder(&args.folder_levels)?;
    check_tag(&args.tag)?;
    let matched = format!(
        "SELECT id FROM movies \
         WHERE (folder_levels=?1 OR folder_levels LIKE ?2 ESCAPE '\\') \
         AND (?3='' OR media_root=?3) AND {MAIN_ONLY}"
    );
    let [folder, descendants, root] = subtree(&args.folder_levels, &args.media_root);
    if args.add {
        let added = run(
            tx,
            &format!(
                "INSERT OR IGNORE INTO tags (movie_id, tag, created_at) \
                 SELECT id, ?4, datetime('now') FROM movies WHERE id IN ({matched})"
            ),
            [&folder, &descendants, &root, &args.tag],
        )?;
        return Ok(Outcome::updated(added));
    }
    if args.tag == WATCHED {
        let ids: Vec<i64> = {
            let mut statement = tx.prepare_cached(&matched).map_err(sqlite_error)?;
            let rows = statement
                .query_map([&folder, &descendants, &root], |row| row.get(0))
                .map_err(sqlite_error)?;
            rows.collect::<Result<_, _>>().map_err(sqlite_error)?
        };
        for id in ids {
            clear_watched(tx, id)?;
        }
    }
    let removed = run(
        tx,
        &format!("DELETE FROM tags WHERE tag=?4 AND movie_id IN ({matched})"),
        [&folder, &descendants, &root, &args.tag],
    )?;
    Ok(Outcome::updated(removed))
}

/// `catalog.folder_specials.set`.
pub fn folder_specials_set(
    tx: &Transaction<'_>,
    args: &FolderSpecialsSet,
) -> Result<Outcome, StoragedError> {
    if args.media_root.is_empty() || args.folder_levels.is_empty() {
        return Err(invalid("`media_root` and `folder_levels` are required"));
    }
    run(
        tx,
        "INSERT INTO folder_special_settings \
         (media_root, folder_levels, show_specials, updated_at) \
         VALUES (?,?,?,datetime('now')) \
         ON CONFLICT(media_root, folder_levels) DO UPDATE SET \
           show_specials=excluded.show_specials, updated_at=datetime('now')",
        rusqlite::params![args.media_root, args.folder_levels, args.show_specials],
    )?;
    Ok(Outcome::new(
        json!({ "show_specials": args.show_specials }),
        1,
    ))
}

/// `catalog.movie.edit`.
pub fn movie_edit(tx: &Transaction<'_>, args: &MovieEdit) -> Result<Outcome, StoragedError> {
    let (names, mut values) = edited_columns(
        &["title", "code", "actress", "release_date", "duration"],
        &args.fields,
        |_| true,
    )?;
    values.push(SqlValue::Integer(args.movie_id));
    let updated = run(
        tx,
        &format!("UPDATE movies SET {names}, updated_at=datetime('now') WHERE id=?"),
        rusqlite::params_from_iter(values),
    )?;
    Ok(Outcome::updated(updated))
}

/// `catalog.movie.delete`; its tags go with it through the foreign key.
pub fn movie_delete(tx: &Transaction<'_>, args: &MovieRef) -> Result<Outcome, StoragedError> {
    let deleted = run(tx, "DELETE FROM movies WHERE id=?", [args.movie_id])?;
    Ok(Outcome::new(json!({ "deleted": deleted }), deleted))
}

fn check_tag(tag: &str) -> Result<(), StoragedError> {
    if tag.is_empty() {
        return Err(invalid("`tag` is required"));
    }
    Ok(())
}

/// `catalog.tags.add`.
pub fn tags_add(tx: &Transaction<'_>, args: &MovieTag) -> Result<Outcome, StoragedError> {
    check_tag(&args.tag)?;
    let added = run(
        tx,
        "INSERT OR IGNORE INTO tags (movie_id, tag, created_at) VALUES (?,?,datetime('now'))",
        rusqlite::params![args.movie_id, args.tag],
    )?;
    Ok(Outcome::new(json!({ "added": added > 0 }), added))
}

/// `catalog.tags.remove`.
pub fn tags_remove(tx: &Transaction<'_>, args: &MovieTag) -> Result<Outcome, StoragedError> {
    if args.tag == WATCHED {
        clear_watched(tx, args.movie_id)?;
    }
    let removed = run(
        tx,
        "DELETE FROM tags WHERE movie_id=? AND tag=?",
        rusqlite::params![args.movie_id, args.tag],
    )?;
    Ok(Outcome::new(json!({ "removed": removed }), removed))
}

/// `catalog.categories.create` and `.update`: `save_category` decides by the id alone.
pub fn categories_save(
    tx: &Transaction<'_>,
    args: &CategorySave,
) -> Result<Outcome, StoragedError> {
    if args.name.is_empty() {
        return Err(invalid("`name` is required"));
    }
    let movie_ids = mt_store::py_json_dumps_ascii(&to_python(&args.movie_ids));
    if let Some(id) = args.id.filter(|id| *id != 0) {
        let updated = run(
            tx,
            "UPDATE categories SET name=?, movie_ids=? WHERE id=?",
            rusqlite::params![args.name, movie_ids, id],
        )?;
        return Ok(Outcome::new(
            json!({ "id": id, "updated": updated }),
            updated,
        ));
    }
    run(
        tx,
        "INSERT INTO categories (name, movie_ids) VALUES (?,?)",
        [&args.name, &movie_ids],
    )?;
    Ok(Outcome::new(json!({ "id": tx.last_insert_rowid() }), 1))
}

/// `catalog.categories.delete`.
pub fn categories_delete(
    tx: &Transaction<'_>,
    args: &CategoryRef,
) -> Result<Outcome, StoragedError> {
    let deleted = run(tx, "DELETE FROM categories WHERE id=?", [args.id])?;
    Ok(Outcome::new(json!({ "deleted": deleted }), deleted))
}

/// `catalog.review.approve`; an extra is never in the queue (DIFF-019).
pub fn review_approve(tx: &Transaction<'_>, args: &MovieRef) -> Result<Outcome, StoragedError> {
    let updated = run(
        tx,
        &format!(
            "UPDATE movies SET pending_review=0, review_candidates=NULL WHERE id=? AND {MAIN_ONLY}"
        ),
        [args.movie_id],
    )?;
    Ok(Outcome::updated(updated))
}

/// `catalog.review.clear`.
pub fn review_clear(tx: &Transaction<'_>) -> Result<Outcome, StoragedError> {
    let updated = run(
        tx,
        &format!("UPDATE movies SET pending_review=0, review_candidates=NULL WHERE {MAIN_ONLY}"),
        [],
    )?;
    Ok(Outcome::updated(updated))
}
