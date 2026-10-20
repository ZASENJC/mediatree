//! Canonical schema dump used by the D1 acceptance and, later, by
//! `admin.restore`'s schema check (DIFF-007).
//!
//! The format is shared with `tools/dump_schema.py` (the Python baseline
//! generator), so a Python dump and a Rust dump of the same database must be
//! **byte-identical**. Everything is sorted so the output does not depend on
//! creation order, SQLite version or row order in `sqlite_master`:
//!
//! ```text
//! # mt-store schema dump v1
//! # source: <label>
//! [objects]
//! --- <type> <name>
//! <sqlite_master.sql verbatim, or <NULL> for auto-indexes>
//! [columns]
//! --- <table>
//! cid=<n> name=<name> type=<decltype> notnull=<0|1> dflt=<text|NULL> pk=<n>
//! [indexes]
//! --- <table>
//! name=<index> unique=<0|1> origin=<c|u|pk> partial=<0|1>
//! [foreign_keys]
//! --- <table>
//! id=<n> seq=<n> table=<t> from=<c> to=<c> on_update=<a> on_delete=<a> match=<m>
//! ```
//!
//! `type`/`name` are ordered by `(type, name)` (indexes before tables, which is
//! what `ORDER BY type, name` yields in SQLite). Column order follows
//! `PRAGMA table_info` (`cid`), i.e. declaration order — which is exactly what
//! an `ALTER TABLE … ADD COLUMN` appends to. `PRAGMA index_list` and
//! `PRAGMA foreign_key_list` have no defined order, so those rows are sorted.

use std::fmt::Write as _;

use rusqlite::Connection;

/// Version tag on the first line of every dump.
pub const DUMP_HEADER: &str = "# mt-store schema dump v1";

/// Renders the schema of `conn` in the shared dump format.
///
/// # Errors
///
/// Propagates `sqlite_master` / `PRAGMA` failures.
pub fn dump_schema(conn: &Connection, source: &str) -> rusqlite::Result<String> {
    let mut out = String::new();
    out.push_str(DUMP_HEADER);
    out.push('\n');
    let _ = writeln!(out, "# source: {source}");

    out.push_str("[objects]\n");
    {
        let mut stmt =
            conn.prepare("SELECT type, name, sql FROM sqlite_master ORDER BY type, name")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let kind: String = row.get(0)?;
            let name: String = row.get(1)?;
            let sql: Option<String> = row.get(2)?;
            let _ = writeln!(out, "--- {kind} {name}");
            out.push_str(sql.as_deref().unwrap_or("<NULL>"));
            out.push('\n');
        }
    }

    let tables = table_names(conn)?;
    dump_columns(conn, &tables, &mut out)?;
    dump_indexes(conn, &tables, &mut out)?;
    dump_foreign_keys(conn, &tables, &mut out)?;
    Ok(out)
}

/// All table names, sorted.
///
/// # Errors
///
/// Propagates the `sqlite_master` query failure.
pub fn table_names(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut stmt =
        conn.prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    rows.collect()
}

fn dump_columns(conn: &Connection, tables: &[String], out: &mut String) -> rusqlite::Result<()> {
    out.push_str("[columns]\n");
    for table in tables {
        let _ = writeln!(out, "--- {table}");
        let mut stmt = conn.prepare(&format!("PRAGMA table_info(\"{table}\")"))?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let cid: i64 = row.get(0)?;
            let name: String = row.get(1)?;
            let decl: String = row.get(2)?;
            let notnull: i64 = row.get(3)?;
            let dflt: Option<String> = row.get(4)?;
            let pk: i64 = row.get(5)?;
            let _ = writeln!(
                out,
                "cid={cid} name={name} type={decl} notnull={notnull} dflt={} pk={pk}",
                dflt.as_deref().unwrap_or("<NULL>")
            );
        }
    }
    Ok(())
}

fn dump_indexes(conn: &Connection, tables: &[String], out: &mut String) -> rusqlite::Result<()> {
    out.push_str("[indexes]\n");
    for table in tables {
        let _ = writeln!(out, "--- {table}");
        let mut stmt = conn.prepare(&format!("PRAGMA index_list(\"{table}\")"))?;
        let mut rows = stmt.query([])?;
        let mut entries: Vec<(String, i64, String, i64)> = Vec::new();
        while let Some(row) = rows.next()? {
            let name: String = row.get(1)?;
            let unique: i64 = row.get(2)?;
            let origin: String = row.get(3)?;
            let partial: i64 = row.get(4)?;
            entries.push((name, unique, origin, partial));
        }
        entries.sort();
        for (name, unique, origin, partial) in entries {
            let _ = writeln!(
                out,
                "name={name} unique={unique} origin={origin} partial={partial}"
            );
        }
    }
    Ok(())
}

/// One row of `PRAGMA foreign_key_list`, in the order the dump prints it.
type ForeignKeyRow = (
    i64,    // id
    i64,    // seq
    String, // table
    String, // from
    String, // to
    String, // on_update
    String, // on_delete
    String, // match
);

fn dump_foreign_keys(
    conn: &Connection,
    tables: &[String],
    out: &mut String,
) -> rusqlite::Result<()> {
    out.push_str("[foreign_keys]\n");
    for table in tables {
        let _ = writeln!(out, "--- {table}");
        let mut stmt = conn.prepare(&format!("PRAGMA foreign_key_list(\"{table}\")"))?;
        let mut rows = stmt.query([])?;
        let mut entries: Vec<ForeignKeyRow> = Vec::new();
        while let Some(row) = rows.next()? {
            entries.push((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
                row.get(7)?,
            ));
        }
        entries.sort();
        for (id, seq, ref_table, from, to, on_update, on_delete, match_) in entries {
            let _ = writeln!(
                out,
                "id={id} seq={seq} table={ref_table} from={from} to={to} \
                 on_update={on_update} on_delete={on_delete} match={match_}"
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dump_is_stable_and_ordered() {
        let a = Connection::open_in_memory().expect("db");
        a.execute_batch(
            "CREATE TABLE zed (id INTEGER PRIMARY KEY, v TEXT);
             CREATE TABLE alpha (id INTEGER PRIMARY KEY, zed_id INTEGER REFERENCES zed(id));
             CREATE INDEX idx_zed_v ON zed(v);",
        )
        .expect("schema");
        let b = Connection::open_in_memory().expect("db");
        b.execute_batch(
            "CREATE TABLE zed (id INTEGER PRIMARY KEY, v TEXT);
             CREATE TABLE alpha (id INTEGER PRIMARY KEY, zed_id INTEGER REFERENCES zed(id));
             CREATE INDEX idx_zed_v ON zed(v);",
        )
        .expect("schema");

        let dump_a = dump_schema(&a, "a").expect("dump");
        let dump_b = dump_schema(&b, "a").expect("dump");
        assert_eq!(dump_a, dump_b, "creation order must not leak into the dump");

        let zed_line = dump_a
            .lines()
            .position(|line| line == "--- table zed")
            .expect("zed in dump");
        let alpha_line = dump_a
            .lines()
            .position(|line| line == "--- table alpha")
            .expect("alpha in dump");
        assert!(alpha_line < zed_line, "tables are sorted by name");
    }
}
