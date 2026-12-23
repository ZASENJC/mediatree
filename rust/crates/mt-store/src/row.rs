//! A SQLite value model that keeps Python's JSON shapes.
//!
//! The catalog queries all start from `dict(sqlite3.Row)` in Python, so the
//! response shape depends on three things a typed struct would hide:
//!
//! 1. **column order** — Python dicts keep `MOVIE_RESPONSE_COLUMNS` order, and
//!    the golden JSON is compared field by field, not byte by byte;
//! 2. **column presence** — `SELECT *` in `get_movie_detail` yields 50 keys, the
//!    list queries yield 35, and `javdb_cache` backfill adds 3 more
//!    (DIFF-027), so the key set is genuinely dynamic;
//! 3. **`NULL` vs absent** — Python's `dict` has `None` for SQL `NULL` but no key
//!    at all when a column is not selected.
//!
//! [`Row`] is therefore an ordered `Vec<(String, Value)>` wrapper, and
//! [`Column`] describes how a SQLite value becomes a [`crate::pyjson::Value`].
//! The Python-facing "SQLite INTEGER is a Python int, SQLite REAL is a Python
//! float" rule is preserved: a value read through [`ColumnType::Integer`] stays
//! an `i64` and is serialised as `6`, never `6.0`.

use rusqlite::types::ValueRef;
use rusqlite::{Error as SqliteError, Row as SqliteRow};

use crate::pyjson::Value;

/// How a column's SQLite storage class maps to a JSON value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnType {
    /// `TEXT` → JSON string, `NULL` → `null`.
    Text,
    /// `INTEGER` → JSON integer (`6`, `0`), `NULL` → `null`.
    ///
    /// Python's `sqlite3` converts an INTEGER column to `int`, so a `duration`
    /// of 120 prints as `120` and never as `120.0`. Reproducing that matters:
    /// `progress_percent` and `playback_position` are explicitly compared in the
    /// goldens, and `1.0` vs `1` is a visible difference.
    Integer,
    /// `REAL`/`INTEGER` → JSON float (`.0` suffix kept), `NULL` → `null`.
    ///
    /// Used where Python applies `float(...)`: `_attach_progress` computes
    /// `duration = float(m.get("duration") or 0)`.
    Real,
    /// `INTEGER` → JSON boolean, `NULL` → `null`.
    ///
    /// Only for columns Python hands back as `bool`; the list queries never do
    /// (they return the raw `0`/`1`), so this is used by the derived fields
    /// (`played`) rather than by the raw column readers.
    Boolean,
    /// Any storage class copied verbatim: `INTEGER` stays int, `REAL` stays
    /// float, `TEXT` stays string, `BLOB` becomes a placeholder string.
    ///
    /// `javdb_score` keeps this because a REAL column holding an integer float
    /// (`4.5`) and a float holding `2.0` must print `4.5` and `2.0`.
    Dynamic,
}

/// One selected column: its name and how to decode it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Column {
    /// The output key, i.e. the column name without any table alias.
    pub name: &'static str,
    /// How the SQLite value becomes JSON.
    pub kind: ColumnType,
}

impl Column {
    /// A `TEXT` column.
    #[must_use]
    pub const fn text(name: &'static str) -> Self {
        Self {
            name,
            kind: ColumnType::Text,
        }
    }

    /// An `INTEGER` column.
    #[must_use]
    pub const fn integer(name: &'static str) -> Self {
        Self {
            name,
            kind: ColumnType::Integer,
        }
    }

    /// A `REAL` column (or an integer that Python coerces with `float()`).
    #[must_use]
    pub const fn real(name: &'static str) -> Self {
        Self {
            name,
            kind: ColumnType::Real,
        }
    }

    /// A column whose JSON type follows its SQLite storage class.
    #[must_use]
    pub const fn dynamic(name: &'static str) -> Self {
        Self {
            name,
            kind: ColumnType::Dynamic,
        }
    }
}

/// A result row as an ordered list of key/value pairs.
///
/// Order is the `SELECT` list order, which is what Python's `dict(row)` produces
/// and what the goldens compare (they are re-sorted on disk, but the JSON *object*
/// order is also reproduced for `py_json_dumps` round-trips).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Row {
    fields: Vec<(String, Value)>,
}

impl Row {
    /// Reads `columns` from `row` positionally: the `SELECT` list must list the
    /// columns in exactly this order.
    ///
    /// # Errors
    ///
    /// Propagates `rusqlite` conversion errors (a `TEXT` column holding a BLOB,
    /// etc.) and [`SqliteError::InvalidColumnIndex`] when the statement selected
    /// fewer columns than `columns` names.
    pub fn read(row: &SqliteRow<'_>, columns: &[Column]) -> Result<Self, SqliteError> {
        let mut fields = Vec::with_capacity(columns.len());
        for (index, column) in columns.iter().enumerate() {
            let raw = row.get_ref(index)?;
            fields.push((column.name.to_owned(), convert(raw, column.kind)));
        }
        Ok(Self { fields })
    }

    /// Reads every selected column by name, using each column's SQLite storage
    /// class (`ColumnType::Dynamic`).
    ///
    /// This is the `SELECT *` path: `get_movie_detail` returns all 50 columns
    /// and reverses *all* of them, and the `review-queue` query has its own
    /// 30-column list, so hard-coding a column list would either drop or invent
    /// keys. The statement supplies the names, exactly like `dict(sqlite3.Row)`.
    ///
    /// # Errors
    ///
    /// Propagates `rusqlite` conversion errors.
    pub fn read_all(row: &SqliteRow<'_>) -> Result<Self, SqliteError> {
        let statement = row.as_ref();
        let count = statement.column_count();
        let mut fields = Vec::with_capacity(count);
        for index in 0..count {
            let name = statement.column_name(index)?.to_owned();
            let raw = row.get_ref(index)?;
            fields.push((name, convert(raw, ColumnType::Dynamic)));
        }
        Ok(Self { fields })
    }

    /// Builds a row from explicit key/value pairs (for derived responses).
    #[must_use]
    pub fn from_fields<I, K>(fields: I) -> Self
    where
        I: IntoIterator<Item = (K, Value)>,
        K: Into<String>,
    {
        Self {
            fields: fields.into_iter().map(|(k, v)| (k.into(), v)).collect(),
        }
    }

    /// Inserts or replaces a field, keeping the original position when replacing
    /// (Python's `dict.__setitem__` semantics, which `m.update({...})` relies on).
    pub fn set<K: Into<String>>(&mut self, key: K, value: Value) {
        let key = key.into();
        if let Some(slot) = self.fields.iter_mut().find(|(name, _)| *name == key) {
            slot.1 = value;
        } else {
            self.fields.push((key, value));
        }
    }

    /// Removes a field and returns its value.
    pub fn take(&mut self, key: &str) -> Option<Value> {
        let index = self.fields.iter().position(|(name, _)| name == key)?;
        Some(self.fields.remove(index).1)
    }

    /// Looks a field up.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.fields
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    }

    /// Whether the key exists at all (Python `key in dict`).
    #[must_use]
    pub fn contains(&self, key: &str) -> bool {
        self.fields.iter().any(|(name, _)| name == key)
    }

    /// The `id` column as an integer, which every catalog row has.
    #[must_use]
    pub fn id(&self) -> Option<i64> {
        self.get("id").and_then(Value::as_i64)
    }

    /// The text of a column, if it holds a string.
    #[must_use]
    pub fn text(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Value::as_str)
    }

    /// The integer of a column, converting a float with a zero fraction.
    #[must_use]
    pub fn integer(&self, key: &str) -> Option<i64> {
        self.get(key).and_then(Value::as_i64)
    }

    /// The float of a column, converting an integer.
    #[must_use]
    pub fn real(&self, key: &str) -> Option<f64> {
        self.get(key).and_then(Value::as_f64)
    }

    /// The fields in order.
    #[must_use]
    pub fn fields(&self) -> &[(String, Value)] {
        &self.fields
    }

    /// Consumes the row into its ordered fields.
    #[must_use]
    pub fn into_fields(self) -> Vec<(String, Value)> {
        self.fields
    }

    /// The row as a [`Value::Object`], ready for [`crate::py_json_dumps`].
    #[must_use]
    pub fn to_value(&self) -> Value {
        Value::Object(self.fields.clone())
    }
}

fn convert(raw: ValueRef<'_>, kind: ColumnType) -> Value {
    match kind {
        ColumnType::Text => match raw {
            ValueRef::Null => Value::Null,
            ValueRef::Text(bytes) => Value::String(String::from_utf8_lossy(bytes).into_owned()),
            // A TEXT column that actually holds a number is possible in a
            // dynamically typed schema; Python would hand back the number, so
            // keep the storage class instead of fabricating a string.
            other => convert(other, ColumnType::Dynamic),
        },
        ColumnType::Integer => match raw {
            ValueRef::Null => Value::Null,
            ValueRef::Integer(value) => Value::Int(value),
            // SQLite's dynamic typing lets a TEXT '5' land in an INTEGER-affinity
            // column only if the writer stored it as a string; Python's
            // sqlite3 would then hand back `'5'`, not `5`.
            other => convert(other, ColumnType::Dynamic),
        },
        ColumnType::Real => match raw {
            ValueRef::Null => Value::Null,
            ValueRef::Integer(value) =>
            {
                #[allow(clippy::cast_precision_loss)]
                Value::Float(value as f64)
            }
            ValueRef::Real(value) => Value::Float(value),
            other => convert(other, ColumnType::Dynamic),
        },
        ColumnType::Boolean => match raw {
            ValueRef::Null => Value::Null,
            ValueRef::Integer(value) => Value::Bool(value != 0),
            other => convert(other, ColumnType::Dynamic),
        },
        ColumnType::Dynamic => match raw {
            ValueRef::Null => Value::Null,
            ValueRef::Integer(value) => Value::Int(value),
            ValueRef::Real(value) => Value::Float(value),
            ValueRef::Text(bytes) => Value::String(String::from_utf8_lossy(bytes).into_owned()),
            ValueRef::Blob(bytes) => Value::String(format!("<blob {} bytes>", bytes.len())),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    #[test]
    fn integer_column_stays_an_integer() {
        let conn = Connection::open_in_memory().expect("db");
        conn.execute_batch("CREATE TABLE t (duration INTEGER, score REAL, name TEXT)")
            .expect("schema");
        conn.execute("INSERT INTO t VALUES (120, 4.5, 'x')", [])
            .expect("row");
        let mut stmt = conn.prepare("SELECT duration, score, name FROM t").unwrap();
        let row = stmt
            .query_row([], |row| {
                Row::read(
                    row,
                    &[
                        Column::integer("duration"),
                        Column::dynamic("score"),
                        Column::text("name"),
                    ],
                )
            })
            .expect("row");
        assert_eq!(row.get("duration"), Some(&Value::Int(120)));
        assert_eq!(row.get("score"), Some(&Value::Float(4.5)));
        assert_eq!(row.get("name"), Some(&Value::String("x".to_owned())));
    }

    #[test]
    fn real_column_promotes_integers_to_float() {
        let conn = Connection::open_in_memory().expect("db");
        conn.execute_batch("CREATE TABLE t (duration INTEGER)")
            .unwrap();
        conn.execute("INSERT INTO t VALUES (120)", []).unwrap();
        let mut stmt = conn.prepare("SELECT duration FROM t").unwrap();
        let row = stmt
            .query_row([], |row| Row::read(row, &[Column::real("duration")]))
            .expect("row");
        assert_eq!(row.get("duration"), Some(&Value::Float(120.0)));
    }

    #[test]
    fn null_stays_null_for_every_kind() {
        let conn = Connection::open_in_memory().expect("db");
        conn.execute_batch("CREATE TABLE t (a TEXT, b INTEGER, c REAL, d)")
            .unwrap();
        conn.execute("INSERT INTO t (a) VALUES (NULL)", []).unwrap();
        let mut stmt = conn.prepare("SELECT a, b, c, d FROM t").unwrap();
        let row = stmt
            .query_row([], |row| {
                Row::read(
                    row,
                    &[
                        Column::text("a"),
                        Column::integer("b"),
                        Column::real("c"),
                        Column::dynamic("d"),
                    ],
                )
            })
            .expect("row");
        for key in ["a", "b", "c", "d"] {
            assert_eq!(row.get(key), Some(&Value::Null), "{key}");
        }
    }

    #[test]
    fn set_keeps_position_and_appends_new_keys() {
        let mut row = Row::from_fields([("a", Value::Int(1)), ("b", Value::Int(2))]);
        row.set("a", Value::Int(9));
        row.set("c", Value::Int(3));
        assert_eq!(
            row.fields()
                .iter()
                .map(|(k, _)| k.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b", "c"]
        );
        assert_eq!(row.get("a"), Some(&Value::Int(9)));
    }

    #[test]
    fn take_removes_the_key() {
        let mut row = Row::from_fields([("a", Value::Int(1)), ("b", Value::Int(2))]);
        assert_eq!(row.take("a"), Some(Value::Int(1)));
        assert!(!row.contains("a"));
        assert_eq!(row.take("zzz"), None);
    }
}
