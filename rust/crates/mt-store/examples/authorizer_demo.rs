//! Minimal end-to-end demonstration of the D2 authorizer, for the acceptance log.
//!
//! Runs the four cases §4.3 names (granted read, denied column, denied table,
//! denied write) against the B6 golden database and prints exactly what each one
//! returns. The assertions live in `tests/readonly_authorizer.rs`; this binary
//! exists so the command and its output can be pasted into the task card.
//!
//! ```text
//! cargo run -p mt-store --example authorizer_demo
//! ```

use std::path::{Path, PathBuf};

use mt_store::readonly::{open_readonly, ReadGrant};

fn database_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("catalog")
        .join("catalog_queries.db")
}

fn main() {
    // A manifest that only grants `movies(id, code)` and `tags(movie_id, tag)`.
    let grant = ReadGrant::new([
        ("movies", vec!["id".to_owned(), "code".to_owned()]),
        ("tags", vec!["movie_id".to_owned(), "tag".to_owned()]),
    ]);
    println!("granted tables: {:?}", grant.tables());
    let store = open_readonly(&database_path(), grant).expect("open");
    let conn = store.connection();
    println!("busy_timeout = {} ms", store.busy_timeout_ms());

    println!("\n[1] granted read: SELECT COUNT(*) FROM movies");
    match conn.query_row("SELECT COUNT(*) FROM movies", [], |row| {
        row.get::<_, i64>(0)
    }) {
        Ok(count) => println!("    OK -> {count}"),
        Err(error) => println!("    ERROR -> {error}"),
    }

    println!("\n[2] denied COLUMN: SELECT title FROM movies");
    match conn.query_row("SELECT title FROM movies LIMIT 1", [], |row| {
        row.get::<_, Option<String>>(0)
    }) {
        Ok(value) => println!("    UNEXPECTED OK -> {value:?}"),
        Err(error) => println!("    ERROR -> {error}"),
    }

    println!("\n[3] denied TABLE: SELECT COUNT(*) FROM library_settings");
    match conn.query_row("SELECT COUNT(*) FROM library_settings", [], |row| {
        row.get::<_, i64>(0)
    }) {
        Ok(value) => println!("    UNEXPECTED OK -> {value}"),
        Err(error) => println!("    ERROR -> {error}"),
    }

    println!("\n[4] denied WRITE: DELETE FROM movies");
    match conn.execute("DELETE FROM movies", []) {
        Ok(rows) => println!("    UNEXPECTED OK -> {rows} rows deleted"),
        Err(error) => println!("    ERROR -> {error}"),
    }

    println!("\n[5] denied PRAGMA: PRAGMA query_only");
    match conn.query_row("PRAGMA query_only", [], |row| row.get::<_, i64>(0)) {
        Ok(value) => println!("    UNEXPECTED OK -> {value}"),
        Err(error) => println!("    ERROR -> {error}"),
    }

    println!("\nrecorded denials:");
    for denial in store.denials() {
        println!("    {}", denial.describe());
    }
}
