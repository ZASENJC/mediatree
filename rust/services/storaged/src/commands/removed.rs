//! `scan.remove_movies` and `scan.restore_movies` (DIFF-121). In Python a file that came
//! back after a cleanup was a new movie, without its progress, tags and edits.

use std::collections::HashSet;

use mt_store::{parse_json, py_json_dumps_ascii, Value as PyValue};
use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::Transaction;
use serde_json::{json, Value as Json};
use storage_api::args::{RemoveMovies, RestoreMovies, RestoredFile};
use storage_api::{ErrorCode, StoragedError, MAX_UPSERT_ITEMS};

use super::scan::check_path;
use super::user_state::has_user_data;
use super::{invalid, optional, run, Audit, Context, Outcome};
use crate::error::sqlite_error;
use crate::removed::{Archive, Columns, SavedMovie};

/// `scan.remove_movies`. The movies are saved first; if that fails, none is removed.
pub fn remove_movies(
    tx: &Transaction<'_>,
    args: &RemoveMovies,
    ctx: Context<'_>,
) -> Result<Outcome, StoragedError> {
    ctx.check_root(&args.media_root)?;
    check_count(args.movies.len())?;
    let categories = Categories::read(tx)?;
    let (mut ids, mut movies) = (HashSet::new(), Vec::new());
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
        if row["path"] == json!(removed.path) && ids.insert(removed.id) {
            let user_data = "SELECT * FROM user_data WHERE item_id=CAST(? AS TEXT)";
            let tags = "SELECT * FROM tags WHERE movie_id=? ORDER BY id";
            movies.push(SavedMovie {
                file: removed.file,
                movie: row,
                user_data: read_rows(tx, user_data, [removed.id])?,
                tags: read_rows(tx, tags, [removed.id])?,
                categories: categories.of(removed.id),
            });
        }
    }
    if !movies.is_empty() {
        ctx.archive.save(&args.media_root, &movies)?;
    }
    let mut removed = 0;
    for id in &ids {
        removed += run(tx, "DELETE FROM movies WHERE id=?", [id])?;
    }
    let mut outcome = Outcome::new(json!({ "removed": removed }), removed);
    outcome.audit = Some(Audit {
        message: "scan.remove_movies executed",
        fields: vec![
            ("media_root", json!(args.media_root)),
            ("requested", json!(args.movies.len())),
            ("removed", json!(removed)),
            ("guard_report", json!(args.guard_report)),
        ],
    });
    Ok(outcome)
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
    let mut paths = HashSet::new();
    let mut restored = Vec::new();
    for file in &args.movies {
        check_path(&file.path, &args.media_root)?;
        let is_first = paths.insert(&file.path);
        if !is_first || !saved.contains_key(&file.entry) {
            continue;
        }
        if !make_room(tx, &file.path, &args.media_root)? {
            continue;
        }
        if let Some(movie) = saved.remove(&file.entry) {
            restore_movie(tx, movie, file, &args.media_root)?;
            restored.push(&file.entry);
        }
    }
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
    saved: SavedMovie,
    file: &RestoredFile,
    media_root: &str,
) -> Result<(), StoragedError> {
    let mut movie = saved.movie;
    movie.insert("path".to_owned(), json!(file.path));
    let id = insert(tx, "movies", movie)?;
    // Rows of the removed movie are still there, unless its id is another movie's now.
    run(
        tx,
        "DELETE FROM user_data WHERE item_id=CAST(? AS TEXT)",
        [id],
    )?;
    for mut row in saved.user_data {
        row.insert("item_id".to_owned(), json!(id.to_string()));
        insert(tx, "user_data", row)?;
    }
    for mut row in saved.tags {
        row.insert("movie_id".to_owned(), json!(id));
        insert(tx, "tags", row)?;
    }
    for category in &saved.categories {
        add_to_category(tx, category, id)?;
    }
    let _ = media_root;
    Ok(())
}

/// Edits of the category since then may have left the missing movie out.
fn add_to_category(tx: &Transaction<'_>, category: &Columns, id: i64) -> Result<(), StoragedError> {
    let key = [
        sql_value(&category["id"]),
        sql_value(&category["created_at"]),
    ];
    let sql = "SELECT movie_ids FROM categories WHERE id=? AND created_at IS ?";
    let stored: Option<Option<String>> =
        optional(tx.query_row(sql, key.each_ref(), |row| row.get(0)))?;
    let Some(PyValue::Array(mut members)) =
        stored.flatten().and_then(|text| parse_json(&text).ok())
    else {
        return Ok(());
    };
    if members.iter().any(|member| member_id(member) == Some(id)) {
        return Ok(());
    }
    members.push(PyValue::Int(id));
    let members = py_json_dumps_ascii(&PyValue::Array(members));
    run(
        tx,
        "UPDATE categories SET movie_ids=? WHERE id=?",
        rusqlite::params![members, key[0]],
    )?;
    Ok(())
}

fn member_id(member: &PyValue) -> Option<i64> {
    match member {
        PyValue::Int(id) => Some(*id),
        PyValue::String(id) => id.parse().ok(),
        _ => None,
    }
}

/// Every category with its members.
struct Categories(Vec<(Columns, HashSet<i64>)>);

impl Categories {
    fn read(tx: &Transaction<'_>) -> Result<Self, StoragedError> {
        let sql = "SELECT id, created_at, movie_ids FROM categories ORDER BY id";
        let rows = read_rows(tx, sql, [])?.into_iter().map(|mut row| {
            let members = row.shift_remove("movie_ids");
            let members = members.as_ref().and_then(Json::as_str).map(parse_json);
            let members = match members {
                Some(Ok(PyValue::Array(members))) => members.iter().filter_map(member_id).collect(),
                _ => HashSet::new(),
            };
            (row, members)
        });
        Ok(Self(rows.collect()))
    }

    fn of(&self, id: i64) -> Vec<Columns> {
        let categories = self.0.iter();
        let own = categories.filter(|(_, members)| members.contains(&id));
        own.map(|(category, _)| category.clone()).collect()
    }
}

fn read_rows(
    tx: &Transaction<'_>,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<Columns>, StoragedError> {
    let mut statement = tx.prepare_cached(sql).map_err(sqlite_error)?;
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
fn insert(tx: &Transaction<'_>, table: &str, mut row: Columns) -> Result<i64, StoragedError> {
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
