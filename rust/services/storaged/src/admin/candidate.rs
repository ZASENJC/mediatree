//! Decides whether an uploaded database can serve as the live one.
//!
//! The copy goes through the real migration and is then compared with a fresh schema.
//! Whatever this build can itself end up with must pass, or its own backups would be
//! refused: old defaults, extra columns and extra tables are therefore allowed as long
//! as they cannot fail or change a write.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::fs::{self, File};
use std::io;
use std::path::Path;

use rusqlite::{Connection, ErrorCode as SqliteCode};
use storage_api::{ErrorCode, StoragedError, VerifyReport};

use super::{integrity, seal};
use crate::error::{io_error, sqlite_error};
use crate::writer::read_page_size;

type Result<T> = std::result::Result<T, StoragedError>;

/// Ids stay far below this. SQLite hands out no more of them after `i64::MAX`, and
/// JavaScript cannot tell larger ones apart.
const MAX_ID: i64 = (1 << 53) - 1;

pub(super) struct Candidate {
    pub verify: VerifyReport,
    /// Rows that name a movie the database does not have. They stay (DIFF-092).
    pub orphans: u64,
    pub bytes: u64,
}

/// Copies `source` to `copy`, migrates the copy and verifies it.
pub(super) fn prepare(source: &Path, copy: &Path, live_page_size: u64) -> Result<Candidate> {
    if fs::metadata(source).map_err(io_error)?.len() == 0 {
        return Err(rejected("the file is empty"));
    }
    // Only the content: the source may be read-only.
    File::open(source)
        .and_then(|mut from| io::copy(&mut from, &mut File::create(copy)?))
        .map_err(io_error)?;
    let conn = Connection::open(copy).map_err(unreadable)?;

    let page_size = read_page_size(&conn).map_err(|error| rejected(error.message))?;
    if page_size != live_page_size {
        return Err(rejected(format!(
            "page size mismatch: candidate {page_size} vs live {live_page_size}"
        )));
    }
    let encoding: String = conn
        .query_row("PRAGMA encoding", [], |row| row.get(0))
        .map_err(unreadable)?;
    if encoding != "UTF-8" {
        return Err(rejected(format!("unsupported text encoding {encoding}")));
    }
    let before = describe(&conn)?;
    if !before.contains_key("movies") {
        return Err(rejected("not a MediaTree database: it lacks movies"));
    }
    let integrity_check = integrity(&conn).map_err(|error| rejected(error.message))?;
    if integrity_check != "ok" {
        let first = integrity_check.lines().next().unwrap_or_default();
        return Err(rejected(format!("integrity_check failed: {first}")));
    }

    mt_store::migrate(&conn).map_err(rejected)?;
    let fresh = Connection::open_in_memory().map_err(sqlite_error)?;
    mt_store::migrate(&fresh).map_err(rejected)?;
    let expected = describe(&fresh)?;
    compare(&describe(&conn)?, &expected)?;
    try_writing(&conn, &expected)?;
    let orphans = count_orphans(&conn).map_err(unreadable)?;
    seal(conn)?;

    let absent = expected.keys().filter(|name| !before.contains_key(*name));
    Ok(Candidate {
        verify: VerifyReport {
            integrity_check,
            absent_tables: absent.cloned().collect(),
            tables: before.into_keys().collect(),
            page_size,
        },
        orphans,
        bytes: fs::metadata(copy).map_err(io_error)?.len(),
    })
}

fn rejected(reason: impl Display) -> StoragedError {
    StoragedError::new(
        ErrorCode::RestoreRejected,
        format!("candidate rejected: {reason}"),
    )
    .with_hint("the live database was not modified")
}

fn unreadable(error: rusqlite::Error) -> StoragedError {
    refused(error, "")
}

/// A full disk is not the candidate's fault.
fn refused(error: rusqlite::Error, doing: &str) -> StoragedError {
    match error.sqlite_error_code() {
        Some(SqliteCode::DiskFull | SqliteCode::SystemIoFailure | SqliteCode::CannotOpen) => {
            sqlite_error(error)
        }
        _ => rejected(format!("{doing}{error}")),
    }
}

#[derive(Debug, Default)]
struct Table {
    columns: BTreeMap<String, Column>,
    /// `unique`, `partial` and the indexed columns; an expression has an empty name.
    indexes: BTreeSet<(bool, bool, Vec<String>)>,
    foreign_keys: BTreeSet<String>,
    clauses: BTreeSet<&'static str>,
}

#[derive(Debug, PartialEq)]
struct Column {
    kind: String,
    required: bool,
    generated: bool,
    has_default: bool,
    primary_key: i64,
}

/// The clauses of a table that change what a write does and that no pragma reports.
const CLAUSES: [&str; 8] = [
    "autoincrement",
    "check",
    "collate",
    "conflict",
    "deferred",
    "generated",
    "strict",
    "without",
];

fn describe(conn: &Connection) -> Result<BTreeMap<String, Table>> {
    let mut statement = conn
        .prepare("SELECT type, name, coalesce(sql, '') FROM sqlite_master WHERE type <> 'index'")
        .map_err(unreadable)?;
    let objects = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .and_then(Iterator::collect::<rusqlite::Result<Vec<(String, String, String)>>>)
        .map_err(unreadable)?;
    let mut tables = BTreeMap::new();
    for (kind, name, sql) in objects {
        let words = keywords(&sql);
        if kind != "table" || words.iter().any(|word| word == "virtual") {
            return Err(rejected(format!("it contains the {kind} {name}")));
        }
        let table = Table {
            columns: columns(conn, &name).map_err(unreadable)?,
            indexes: indexes(conn, &name).map_err(unreadable)?,
            foreign_keys: foreign_keys(conn, &name).map_err(unreadable)?,
            clauses: CLAUSES
                .into_iter()
                .filter(|clause| words.iter().any(|word| word == clause))
                .collect(),
        };
        tables.insert(name.to_ascii_lowercase(), table);
    }
    Ok(tables)
}

fn columns(conn: &Connection, table: &str) -> rusqlite::Result<BTreeMap<String, Column>> {
    let mut columns = BTreeMap::new();
    conn.pragma(None, "table_xinfo", table, |row| {
        let name: String = row.get("name")?;
        let column = Column {
            kind: row.get::<_, String>("type")?.to_ascii_uppercase(),
            required: row.get("notnull")?,
            generated: row.get::<_, i64>("hidden")? != 0,
            has_default: row.get::<_, Option<String>>("dflt_value")?.is_some(),
            primary_key: row.get("pk")?,
        };
        columns.insert(name.to_ascii_lowercase(), column);
        Ok(())
    })?;
    Ok(columns)
}

fn indexes(
    conn: &Connection,
    table: &str,
) -> rusqlite::Result<BTreeSet<(bool, bool, Vec<String>)>> {
    let mut found = Vec::new();
    conn.pragma(None, "index_list", table, |row| {
        found.push((
            row.get::<_, String>("name")?,
            row.get("unique")?,
            row.get("partial")?,
        ));
        Ok(())
    })?;
    let mut indexes = BTreeSet::new();
    for (name, unique, partial) in found {
        let mut columns = Vec::new();
        conn.pragma(None, "index_info", &name, |row| {
            let column: Option<String> = row.get("name")?;
            columns.push(column.unwrap_or_default().to_ascii_lowercase());
            Ok(())
        })?;
        indexes.insert((unique, partial, columns));
    }
    Ok(indexes)
}

fn foreign_keys(conn: &Connection, table: &str) -> rusqlite::Result<BTreeSet<String>> {
    let mut keys = BTreeSet::new();
    conn.pragma(None, "foreign_key_list", table, |row| {
        let part = |name: &str| row.get::<_, Option<String>>(name);
        let key = [
            part("from")?,
            part("table")?,
            part("to")?,
            part("on_update")?,
            part("on_delete")?,
        ];
        keys.insert(
            key.map(Option::unwrap_or_default)
                .join(" ")
                .to_ascii_lowercase(),
        );
        Ok(())
    })?;
    Ok(keys)
}

/// The words of a statement in lower case, without comments, literals and quoted names.
fn keywords(sql: &str) -> Vec<String> {
    let mut words = vec![String::new()];
    let mut rest = sql.chars().peekable();
    while let Some(c) = rest.next() {
        let closing = match c {
            '\'' | '"' | '`' => Some(c),
            '[' => Some(']'),
            '-' if rest.peek() == Some(&'-') => Some('\n'),
            _ => None,
        };
        if let Some(closing) = closing {
            // A doubled quote opens the next literal at once, which skips it as well.
            rest.by_ref().find(|c| *c == closing);
        } else if c == '/' && rest.next_if_eq(&'*').is_some() {
            let mut last = ' ';
            rest.by_ref()
                .find(|c| std::mem::replace(&mut last, *c) == '*' && *c == '/');
        } else if c.is_alphanumeric() || c == '_' {
            if let Some(word) = words.last_mut() {
                word.push(c.to_ascii_lowercase());
            }
            continue;
        }
        words.push(String::new());
    }
    words
}

fn compare(actual: &BTreeMap<String, Table>, expected: &BTreeMap<String, Table>) -> Result<()> {
    for (name, want) in expected {
        let have = actual
            .get(name)
            .ok_or_else(|| rejected(format!("it lacks the table {name}")))?;
        for (column, shape) in &want.columns {
            if have.columns.get(column) != Some(shape) {
                return Err(rejected(format!("the column {name}.{column} differs")));
            }
        }
        let blocks_inserts =
            |column: &Column| column.generated || (column.required && !column.has_default);
        let extra = have
            .columns
            .iter()
            .find(|(column, shape)| !want.columns.contains_key(*column) && blocks_inserts(shape));
        if let Some((column, _)) = extra {
            return Err(rejected(format!("the column {name}.{column} is unknown")));
        }
        // Any of these can refuse a row that another library would take.
        let extra_condition =
            have.indexes
                .difference(&want.indexes)
                .any(|(unique, partial, columns)| {
                    *unique || *partial || columns.contains(&String::new())
                });
        if extra_condition || !want.indexes.is_subset(&have.indexes) {
            return Err(rejected(format!("the indexes of {name} differ")));
        }
        if have.foreign_keys != want.foreign_keys || have.clauses != want.clauses {
            return Err(rejected(format!("the constraints of {name} differ")));
        }
    }
    let extra = actual
        .iter()
        .find(|(name, table)| !expected.contains_key(*name) && !table.foreign_keys.is_empty());
    if let Some((name, _)) = extra {
        return Err(rejected(format!("the table {name} refers to other tables")));
    }
    Ok(())
}

/// Adds a row to every table and takes it back: only a real write shows that a default
/// fails or that the ids have run out.
fn try_writing(conn: &Connection, tables: &BTreeMap<String, Table>) -> Result<()> {
    let trial = conn.unchecked_transaction().map_err(unreadable)?;
    // The row in `tags` names no real movie.
    trial
        .pragma_update(None, "defer_foreign_keys", true)
        .map_err(unreadable)?;
    let spent: Option<String> = trial
        .query_row(
            "SELECT MIN(name) FROM sqlite_sequence WHERE seq > ?",
            [MAX_ID],
            |row| row.get(0),
        )
        .map_err(unreadable)?;
    if let Some(name) = spent {
        return Err(rejected(format!("the ids of {name} are used up")));
    }
    for (name, table) in tables {
        if name.starts_with("sqlite_") {
            continue;
        }
        let given = table.columns.iter().filter(|(_, column)| {
            !column.has_default && (column.primary_key == 0 || column.kind == "TEXT")
        });
        let (names, values): (Vec<_>, Vec<_>) = given
            .map(|(name, column)| {
                let value = match column.kind.as_str() {
                    "TEXT" => "'restore check'",
                    _ => "1",
                };
                (format!("\"{name}\""), value)
            })
            .unzip();
        let (names, values) = (names.join(","), values.join(","));
        trial
            .execute(
                &format!("INSERT INTO \"{name}\" ({names}) VALUES ({values})"),
                [],
            )
            .map_err(|error| refused(error, &format!("a test write to {name} failed: ")))?;
    }
    Ok(())
}

/// Counts rows per table as CCR-007 defines them. Category members are compared the way
/// SQLite compares them with `movies.id`, so `"01"` names movie 1.
fn count_orphans(conn: &Connection) -> rusqlite::Result<u64> {
    conn.query_row(
        "SELECT (SELECT COUNT(*) FROM tags WHERE movie_id NOT IN (SELECT id FROM movies))
              + (SELECT COUNT(*) FROM user_data
                 WHERE item_id NOT IN (SELECT CAST(id AS TEXT) FROM movies))
              + (SELECT COUNT(*) FROM categories WHERE EXISTS (
                   SELECT 1 FROM json_each(CASE WHEN json_valid(movie_ids) THEN movie_ids ELSE '[]' END) AS member
                   WHERE typeof(member.key) = 'integer'
                     AND member.type IN ('integer', 'real', 'text')
                     AND member.value = CAST(member.value AS INTEGER)
                     AND NOT EXISTS (SELECT 1 FROM movies WHERE id = member.value)))",
        [],
        |row| row.get::<_, i64>(0).map(i64::unsigned_abs),
    )
}
