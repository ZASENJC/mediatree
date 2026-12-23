//! `scan.remove_movies` and `scan.restore_movies` (DIFF-121). In Python a file that came
//! back after a cleanup was a new movie, without its progress, tags and edits.

use std::collections::HashSet;

use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{Connection, Transaction};
use serde_json::{json, Value as Json};
use storage_api::args::{RemoveMovies, RemovedFile, RestoreMovies, RestoredFile};
use storage_api::{ErrorCode, StoragedError, MAX_UPSERT_ITEMS};

use super::memberships::Memberships;
use super::moves::{after_rename, is_blank, vacate};
use super::scan::check_path;
use super::user_state::{has_progress, is_in_use, WATCHED};
use super::{invalid, optional, run, Audit, Context, Outcome};
use crate::error::sqlite_error;
use crate::removed::{Archive, Columns, SavedMovie};

const FORGET_PROGRESS: &str = "DELETE FROM user_data WHERE item_id=CAST(? AS TEXT)";

/// `scan.remove_movies`. The movies are saved first; if that fails, none is removed.
pub fn remove_movies(
    tx: &Transaction<'_>,
    args: &RemoveMovies,
    ctx: Context<'_>,
) -> Result<Outcome, StoragedError> {
    ctx.check_root(&args.media_root)?;
    check_count(args.movies.len())?;
    let mut categories = Memberships::read(tx)?;
    let (mut ids, mut movies) = (HashSet::new(), Vec::new());
    for removed in &args.movies {
        let movie = read_movie(tx, removed, &args.media_root, &categories)?;
        let Some(mut movie) = movie.filter(|_| ids.insert(removed.id)) else {
            continue;
        };
        if let Some(heir) = heir(tx, args, removed)? {
            inherit(tx, heir, removed.id, &mut movie, &mut categories)?;
        }
        movies.push(movie);
    }
    if !movies.is_empty() {
        ctx.archive.save(&args.media_root, &movies)?;
    }
    let mut removed = 0;
    for id in &ids {
        removed += run(tx, "DELETE FROM movies WHERE id=?", [id])?;
    }
    categories.write(tx)?;
    let inherited = movies.iter().filter(|movie| movie.is_progress_given);
    let mut outcome = Outcome::new(json!({ "removed": removed }), removed);
    outcome.archived = archived(&movies);
    outcome.audit = Some(Audit {
        message: "scan.remove_movies executed",
        fields: vec![
            ("media_root", json!(args.media_root)),
            ("requested", json!(args.movies.len())),
            ("removed", json!(removed)),
            ("inherited", json!(inherited.count())),
            ("guard_report", json!(args.guard_report)),
        ],
    });
    Ok(outcome)
}

/// `None` when the row is not there any more.
fn read_movie(
    tx: &Transaction<'_>,
    removed: &RemovedFile,
    media_root: &str,
    categories: &Memberships,
) -> Result<Option<SavedMovie>, StoragedError> {
    let row = read_rows(tx, "SELECT * FROM movies WHERE id=?", [removed.id])?.pop();
    let Some(row) = row else { return Ok(None) };
    if row["media_root"] != json!(media_root) {
        return Err(StoragedError::new(
            ErrorCode::ScopeMismatch,
            format!("movie {} does not belong to `{media_root}`", removed.id),
        ));
    }
    if row["path"] != json!(removed.path) {
        return Ok(None);
    }
    Ok(Some(SavedMovie {
        file: removed.file,
        is_in_use: is_in_use(tx, removed.id)?,
        is_progress_given: false,
        movie: row,
        user_data: user_data(tx, removed.id)?,
        tags: tags(tx, removed.id)?,
        categories: categories.of(removed.id),
    }))
}

/// The row that has the same movie as a removed one, and stays.
fn heir(
    tx: &Transaction<'_>,
    args: &RemoveMovies,
    removed: &RemovedFile,
) -> Result<Option<i64>, StoragedError> {
    let sql = "SELECT id FROM movies WHERE path=? AND media_root=?";
    let heir = [removed.heir.as_deref(), Some(&args.media_root)];
    let heir: Option<i64> = optional(tx.query_row(sql, heir, |row| row.get(0)))?;
    Ok(heir.filter(|id| args.movies.iter().all(|movie| movie.id != *id)))
}

/// Gives a movie the tags and categories of a removed one, and its progress unless it has
/// some. That is taken out of what is `saved`, or a restore would bring the same progress
/// back for another file.
fn inherit(
    tx: &Transaction<'_>,
    heir: i64,
    removed: i64,
    saved: &mut SavedMovie,
    categories: &mut Memberships,
) -> Result<(), StoragedError> {
    if has_progress(tx, removed)? && !has_progress(tx, heir)? {
        run(tx, FORGET_PROGRESS, [heir])?;
        run(
            tx,
            "UPDATE user_data SET item_id=CAST(? AS TEXT) WHERE item_id=CAST(? AS TEXT)",
            [heir, removed],
        )?;
        saved.is_progress_given = true;
        saved.user_data.clear();
        saved.tags.retain(|row| row["tag"] != json!(WATCHED));
        saved.is_in_use = !saved.tags.is_empty() || !saved.categories.is_empty();
    }
    run(
        tx,
        "INSERT OR IGNORE INTO tags (movie_id, tag, created_at) \
         SELECT ?, tag, created_at FROM tags WHERE movie_id=? AND (tag!=? OR ?) ORDER BY id",
        rusqlite::params![heir, removed, WATCHED, saved.is_progress_given],
    )?;
    categories.share(removed, heir);
    Ok(())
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
    let mut saved = ctx.archive.load(tx, &args.media_root, entries)?;
    let mut categories = Memberships::read(tx)?;
    let mut paths = HashSet::new();
    let mut replaced = Vec::new();
    let (mut restored, mut keys) = (Vec::new(), Vec::new());
    for file in &args.movies {
        check_path(&file.path, &args.media_root)?;
        let is_first = paths.insert(&file.path);
        if !is_first || !saved.contains_key(&file.entry) {
            continue;
        }
        if is_still_there(tx, &saved[&file.entry], &file.path)? {
            continue;
        }
        let there = file.replaces.as_ref().filter(|row| row.path == file.path);
        let there = there
            .map(|row| read_movie(tx, row, &args.media_root, &categories))
            .transpose()?
            .flatten()
            .zip(there);
        if let Some((_, row)) = &there {
            vacate(tx, row.id)?;
        } else if !make_room(tx, &file.path, &args.media_root)? {
            continue;
        }
        let Some(movie) = saved.remove(&file.entry) else {
            continue;
        };
        let id = restore_movie(tx, movie, file, &mut categories)?;
        keys.push((Archive::key(&args.media_root, &file.entry), id));
        restored.push(&file.entry);
        if let Some((mut movie, row)) = there {
            if row.heir.is_some() {
                inherit(tx, id, row.id, &mut movie, &mut categories)?;
            }
            run(tx, "DELETE FROM movies WHERE id=?", [row.id])?;
            replaced.push(movie);
        }
    }
    if !replaced.is_empty() {
        ctx.archive.save(&args.media_root, &replaced)?;
    }
    categories.write(tx)?;
    let rows = restored.len() as u64;
    let mut outcome = Outcome::new(json!({ "restored": restored }), rows);
    outcome.restored = keys;
    outcome.archived = archived(&replaced);
    outcome.audit = Some(Audit {
        message: "scan.restore_movies executed",
        fields: vec![
            ("media_root", json!(args.media_root)),
            ("requested", json!(args.movies.len())),
            ("restored", json!(rows)),
            ("replaced", json!(replaced.len())),
        ],
    });
    Ok(outcome)
}

/// The ids of saved movies that have everything an earlier state of them had.
fn archived(movies: &[SavedMovie]) -> Vec<i64> {
    let complete = movies.iter().filter(|movie| !movie.is_progress_given);
    complete
        .filter_map(|movie| movie.movie["id"].as_i64())
        .collect()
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
/// before the removal. Another file must not get the same progress then.
fn is_still_there(
    tx: &Transaction<'_>,
    saved: &SavedMovie,
    path: &str,
) -> Result<bool, StoragedError> {
    let id = saved.movie["id"].as_i64().unwrap_or_default();
    let sql = "SELECT path FROM movies WHERE id=? AND media_root IS ?";
    let row = rusqlite::params![id, sql_value(&saved.movie["media_root"])];
    let there: Option<String> = optional(tx.query_row(sql, row, |row| row.get(0)))?;
    let Some(there) = there.filter(|there| there != path) else {
        return Ok(false);
    };
    // The id may also be that of a movie which was added after the restore.
    let has_same_progress = || Ok(user_data(tx, id)? == saved.user_data);
    Ok(saved.movie["path"] == there || !saved.user_data.is_empty() && has_same_progress()?)
}

/// Removes the row at `path` if only scans have written to it. Returns whether the path is free.
fn make_room(tx: &Transaction<'_>, path: &str, media_root: &str) -> Result<bool, StoragedError> {
    let sql = "SELECT id, media_root IS ? FROM movies WHERE path=?";
    let there: Option<(i64, bool)> = optional(tx.query_row(sql, [media_root, path], |row| {
        Ok((row.get(0)?, row.get(1)?))
    }))?;
    let Some((id, is_own)) = there else {
        return Ok(true);
    };
    if !is_own || !is_blank(tx, id)? {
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
) -> Result<i64, StoragedError> {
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
    run(tx, FORGET_PROGRESS, [id])?;
    run(tx, "DELETE FROM tags WHERE movie_id=?", [id])?;
    for mut row in saved.user_data {
        row.insert("item_id".to_owned(), json!(id.to_string()));
        insert(tx, "user_data", row)?;
    }
    for mut row in saved.tags {
        row.insert("movie_id".to_owned(), json!(id));
        insert(tx, "tags", row)?;
    }
    categories.assign(tx, id, &saved.categories, old_id != json!(id))?;
    Ok(id)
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
    if saved.is_progress_given {
        return Ok(all_same(std::slice::from_ref(&saved.movie), &rows));
    }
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
