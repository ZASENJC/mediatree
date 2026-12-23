//! `scan.remove_movies` and `scan.restore_movies` (DIFF-121). In Python a file that came
//! back after a cleanup was a new movie, without its progress, tags and edits.

use std::collections::HashSet;

use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{Connection, Transaction};
use serde_json::{json, Value as Json};
use storage_api::args::{RemoveMovies, RemovedFile, RestoreMovies, RestoredFile};
use storage_api::{ErrorCode, StoragedError, MAX_UPSERT_ITEMS};

use super::memberships::Memberships;
use super::moves::after_rename;
use super::scan::check_path;
use super::user_state::{has_user_data, is_in_use};
use super::{invalid, optional, run, Audit, Context, Outcome};
use crate::error::sqlite_error;
use crate::removed::{Archive, Columns, SavedMovie};

/// `scan.remove_movies`. The movies are saved first; if that fails, none is removed. One whose
/// progress goes to its heir is not saved, or a restore would bring the same progress back
/// for another file.
pub fn remove_movies(
    tx: &Transaction<'_>,
    args: &RemoveMovies,
    ctx: Context<'_>,
) -> Result<Outcome, StoragedError> {
    ctx.check_root(&args.media_root)?;
    check_count(args.movies.len())?;
    let mut categories = Memberships::read(tx)?;
    let (mut ids, mut movies) = (HashSet::new(), Vec::new());
    let mut inherited = 0;
    for removed in &args.movies {
        let row = read_rows(tx, "SELECT * FROM movies WHERE id=?", [removed.id])?.pop();
        let Some(row) = row else { continue };
        if row["media_root"] != json!(args.media_root) {
            return Err(StoragedError::new(
                ErrorCode::ScopeMismatch,
                format!(
                    "movie {} does not belong to `{}`",
                    removed.id, args.media_root
                ),
            ));
        }
        if row["path"] != json!(removed.path) || !ids.insert(removed.id) {
            continue;
        }
        let movie = SavedMovie {
            file: removed.file,
            movie: row,
            user_data: user_data(tx, removed.id)?,
            tags: tags(tx, removed.id)?,
            categories: categories.of(removed.id),
        };
        if let Some(heir) = heir(tx, args, removed, &categories)? {
            give(tx, heir, movie, &mut categories, false)?;
            inherited += 1;
        } else {
            movies.push(movie);
        }
    }
    if !movies.is_empty() {
        ctx.archive.save(&args.media_root, &movies)?;
    }
    let mut removed = 0;
    for id in &ids {
        removed += run(tx, "DELETE FROM movies WHERE id=?", [id])?;
    }
    categories.write(tx)?;
    let mut outcome = Outcome::new(json!({ "removed": removed }), removed);
    outcome.audit = Some(Audit {
        message: "scan.remove_movies executed",
        fields: vec![
            ("media_root", json!(args.media_root)),
            ("requested", json!(args.movies.len())),
            ("removed", json!(removed)),
            ("inherited", json!(inherited)),
            ("guard_report", json!(args.guard_report)),
        ],
    });
    Ok(outcome)
}

/// The row that gets the progress of a removed one: it has none, and it stays.
fn heir(
    tx: &Transaction<'_>,
    args: &RemoveMovies,
    removed: &RemovedFile,
    categories: &Memberships,
) -> Result<Option<i64>, StoragedError> {
    let sql = "SELECT id FROM movies WHERE path=? AND media_root=?";
    let heir = [removed.heir.as_deref(), Some(&args.media_root)];
    let heir = optional(tx.query_row(sql, heir, |row| row.get(0)))?;
    let Some(heir) = heir.filter(|id| args.movies.iter().all(|movie| movie.id != *id)) else {
        return Ok(None);
    };
    // Categories that were given to it a moment ago are not in the database yet.
    let is_free = !is_in_use(tx, heir)? && categories.of(heir).is_empty();
    Ok((is_free && is_in_use(tx, removed.id)?).then_some(heir))
}

/// `scan.restore_movies`. Whatever cannot be restored stays in the archive.
pub fn restore_movies(
    tx: &Transaction<'_>,
    args: &RestoreMovies,
    ctx: Context<'_>,
) -> Result<Outcome, StoragedError> {
    ctx.check_root(&args.media_root)?;
    check_count(args.movies.len())?;
    let entries = args.movies.iter().map(|file| file.entry.as_str());
    let mut saved = ctx.archive.load(&args.media_root, entries);
    let mut categories = Memberships::read(tx)?;
    let mut paths = HashSet::new();
    let mut restored = Vec::new();
    for file in &args.movies {
        check_path(&file.path, &args.media_root)?;
        let is_first = paths.insert(&file.path);
        if !is_first || !saved.contains_key(&file.entry) {
            continue;
        }
        let is_elsewhere = is_still_there(tx, &saved[&file.entry], &file.path)?;
        if is_elsewhere || !make_room(tx, &file.path, &args.media_root)? {
            continue;
        }
        if let Some(movie) = saved.remove(&file.entry) {
            restore_movie(tx, movie, file, &mut categories)?;
            restored.push(&file.entry);
        }
    }
    categories.write(tx)?;
    let rows = restored.len() as u64;
    let mut outcome = Outcome::new(json!({ "restored": restored }), rows);
    let keys = restored.iter();
    outcome.restored = keys
        .map(|entry| Archive::key(&args.media_root, entry))
        .collect();
    outcome.audit = Some(Audit {
        message: "scan.restore_movies executed",
        fields: vec![
            ("media_root", json!(args.media_root)),
            ("requested", json!(args.movies.len())),
            ("restored", json!(rows)),
        ],
    });
    Ok(outcome)
}

fn check_count(count: usize) -> Result<(), StoragedError> {
    if count > MAX_UPSERT_ITEMS {
        return Err(invalid(format!(
            "at most {MAX_UPSERT_ITEMS} movies per request"
        )));
    }
    Ok(())
}

/// Whether the movie itself is in the database, as after `admin.restore` of a backup from
/// before the removal. A copy of its file must not get its progress then.
fn is_still_there(
    tx: &Transaction<'_>,
    saved: &SavedMovie,
    path: &str,
) -> Result<bool, StoragedError> {
    let (id, saved_path) = (&saved.movie["id"], &saved.movie["path"]);
    let sql = "SELECT EXISTS(SELECT 1 FROM movies WHERE id=?1 AND path=?2 AND path!=?3)";
    let row = rusqlite::params![sql_value(id), sql_value(saved_path), path];
    tx.query_row(sql, row, |row| row.get(0))
        .map_err(sqlite_error)
}

/// Removes the row at `path` unless it has user data. Returns whether the path is free.
fn make_room(tx: &Transaction<'_>, path: &str, media_root: &str) -> Result<bool, StoragedError> {
    let sql = "SELECT id, media_root IS ? FROM movies WHERE path=?";
    let there: Option<(i64, bool)> = optional(tx.query_row(sql, [media_root, path], |row| {
        Ok((row.get(0)?, row.get(1)?))
    }))?;
    let Some((id, is_own)) = there else {
        return Ok(true);
    };
    if !is_own || has_user_data(tx, id)? {
        return Ok(false);
    }
    run(tx, "DELETE FROM movies WHERE id=?", [id])?;
    Ok(true)
}

fn restore_movie(
    tx: &Transaction<'_>,
    mut saved: SavedMovie,
    file: &RestoredFile,
    categories: &mut Memberships,
) -> Result<(), StoragedError> {
    let mut movie = std::mem::take(&mut saved.movie);
    let (old_id, old_path) = (movie["id"].clone(), movie["path"].clone());
    let media_root = movie["media_root"].as_str().unwrap_or_default();
    let library = format!("{}/", media_root.trim_end_matches('/'));
    movie.insert("path".to_owned(), json!(file.path));
    let id = insert(tx, "movies", movie)?;
    let old_path = old_path.as_str().unwrap_or_default();
    if old_path != file.path || file.forget_scraped {
        after_rename(tx, old_path, &file.path, &library, file.forget_scraped)?;
    }
    // Rows under a free id are those of the removed movie, or of another one if the database
    // was replaced by a backup.
    let is_new_id = old_id != json!(id);
    give(tx, id, saved, categories, is_new_id)
}

/// Gives a movie the progress, tags and categories of a removed one, instead of its own.
fn give(
    tx: &Transaction<'_>,
    id: i64,
    saved: SavedMovie,
    categories: &mut Memberships,
    is_new_id: bool,
) -> Result<(), StoragedError> {
    let forget = "DELETE FROM user_data WHERE item_id=CAST(? AS TEXT)";
    run(tx, forget, [id])?;
    run(tx, "DELETE FROM tags WHERE movie_id=?", [id])?;
    for mut row in saved.user_data {
        row.insert("item_id".to_owned(), json!(id.to_string()));
        insert(tx, "user_data", row)?;
    }
    for mut row in saved.tags {
        row.insert("movie_id".to_owned(), json!(id));
        insert(tx, "tags", row)?;
    }
    categories.assign(tx, id, &saved.categories, is_new_id)
}

/// Whether the database has this movie exactly as it was saved.
pub(crate) fn is_unchanged(conn: &Connection, saved: &SavedMovie) -> Result<bool, StoragedError> {
    let id = saved.movie["id"].as_i64().unwrap_or_default();
    let rows = read_rows(conn, "SELECT * FROM movies WHERE id=?", [id])?;
    let same = |saved: &Columns, row: &Columns| {
        let mut saved = saved.iter();
        saved.all(|(name, value)| row.get(name) == Some(value))
    };
    let all_same = |saved: &[Columns], rows: &[Columns]| {
        saved.len() == rows.len() && saved.iter().zip(rows).all(|(saved, row)| same(saved, row))
    };
    Ok(all_same(std::slice::from_ref(&saved.movie), &rows)
        && all_same(&saved.user_data, &user_data(conn, id)?)
        && all_same(&saved.tags, &tags(conn, id)?))
}

fn user_data(conn: &Connection, id: i64) -> Result<Vec<Columns>, StoragedError> {
    let sql = "SELECT * FROM user_data WHERE item_id=CAST(? AS TEXT) ORDER BY user_id";
    read_rows(conn, sql, [id])
}

fn tags(conn: &Connection, id: i64) -> Result<Vec<Columns>, StoragedError> {
    read_rows(
        conn,
        "SELECT * FROM tags WHERE movie_id=? ORDER BY id",
        [id],
    )
}

pub(super) fn read_rows(
    conn: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<Columns>, StoragedError> {
    let mut statement = conn.prepare_cached(sql).map_err(sqlite_error)?;
    let names: Vec<String> = statement.column_names().map(str::to_owned).collect();
    let rows = statement.query_map(params, |row| {
        let names = names.iter().enumerate();
        names
            .map(|(index, name)| Ok((name.clone(), saved_value(row.get_ref(index)?))))
            .collect()
    });
    rows.and_then(Iterator::collect).map_err(sqlite_error)
}

/// Inserts a row and returns its rowid. An id that is taken by now is replaced by a new one,
/// and columns of a later release are left out.
pub(super) fn insert(
    tx: &Transaction<'_>,
    table: &str,
    mut row: Columns,
) -> Result<i64, StoragedError> {
    if let Some(id) = row.get("id").and_then(Json::as_i64) {
        let taken = format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE id=?)");
        let mut taken = tx.prepare_cached(&taken).map_err(sqlite_error)?;
        if taken
            .query_row([id], |row| row.get(0))
            .map_err(sqlite_error)?
        {
            row.shift_remove("id");
        }
    }
    let mut columns = tx
        .prepare_cached("SELECT name FROM pragma_table_info(?)")
        .map_err(sqlite_error)?;
    let columns = columns.query_map([table], |row| row.get::<_, String>(0));
    let columns: HashSet<String> = columns.and_then(Iterator::collect).map_err(sqlite_error)?;
    row.retain(|name, _| columns.contains(name));
    let names: Vec<_> = row.keys().map(|name| format!("\"{name}\"")).collect();
    let marks = vec!["?"; names.len()].join(", ");
    run(
        tx,
        &format!(
            "INSERT INTO {table} ({}) VALUES ({marks})",
            names.join(", ")
        ),
        rusqlite::params_from_iter(row.values().map(sql_value)),
    )?;
    Ok(tx.last_insert_rowid())
}

fn saved_value(value: ValueRef<'_>) -> Json {
    match value {
        ValueRef::Null => Json::Null,
        ValueRef::Integer(number) => json!(number),
        // The shortest text that reads back as the same number.
        ValueRef::Real(number) => json!({ "real": number.to_string() }),
        ValueRef::Text(text) => json!(String::from_utf8_lossy(text)),
        ValueRef::Blob(bytes) => {
            let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
            json!({ "blob": hex })
        }
    }
}

fn sql_value(value: &Json) -> SqlValue {
    let tagged = |tag: &str| value.get(tag).and_then(Json::as_str);
    if let Some(real) = tagged("real").and_then(|text| text.parse().ok()) {
        return SqlValue::Real(real);
    }
    if let Some(hex) = tagged("blob") {
        let bytes = hex.as_bytes().chunks(2).filter_map(|pair| {
            let pair = std::str::from_utf8(pair).ok()?;
            u8::from_str_radix(pair, 16).ok()
        });
        return SqlValue::Blob(bytes.collect());
    }
    match value {
        Json::Number(number) => number.as_i64().map_or(SqlValue::Null, SqlValue::Integer),
        Json::String(text) => SqlValue::Text(text.clone()),
        _ => SqlValue::Null,
    }
}
