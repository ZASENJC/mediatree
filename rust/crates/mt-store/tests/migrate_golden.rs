//! D1 acceptance: the Rust migration must reproduce the frozen Python schema.
//!
//! The golden files under `tests/fixtures/golden/` were produced by running the
//! real `backend/app/db/migrations.py:init_schema()` with `python3.11` and
//! dumping the result with `tools/dump_schema.py`; the format is documented in
//! [`mt_store::schema`]. The legacy databases under `tests/fixtures/legacy/`
//! were rebuilt from the historical `executescript` blocks with
//! `tools/make_legacy_db.py`.
//!
//! Regenerating the fixtures is a deliberate act (they encode the Python
//! baseline), so these tests read them from disk instead of generating them.

use std::path::{Path, PathBuf};

use mt_store::migrate::{configure_connection, migrate, open_and_migrate};
use mt_store::schema::dump_schema;

fn fixture(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(relative)
}

fn read_text(relative: &str) -> String {
    let path = fixture(relative);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read golden fixture {}: {error}", path.display()))
}

/// Copies a fixture database into a scratch directory so the test can mutate it.
fn scratch_copy(relative: &str, name: &str) -> PathBuf {
    let source = fixture(relative);
    let dir = std::env::temp_dir().join(format!("mt-store-d1-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let target = dir.join(name);
    for suffix in ["", "-wal", "-shm"] {
        let candidate = PathBuf::from(format!("{}{suffix}", target.display()));
        let _ = std::fs::remove_file(candidate);
    }
    std::fs::copy(&source, &target).unwrap_or_else(|error| {
        panic!("copy {} -> {}: {error}", source.display(), target.display())
    });
    target
}

fn scratch_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mt-store-d1-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

#[test]
fn empty_database_matches_python_golden() {
    let target = scratch_dir().join("empty.db");
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", target.display()));
    }
    let (conn, report) = open_and_migrate(&target).expect("migration");
    assert_eq!(
        report.tolerated, 38,
        "36 movies ALTERs and both tags statements all fail on an empty database"
    );

    let golden = read_text("golden/empty.schema.txt");
    // `# source:` is a label, not part of the schema: compare everything after it.
    let rust = dump_schema(&conn, "").expect("dump");
    let rust = strip_source(&rust);
    let golden = strip_source(&golden);
    assert_eq!(
        rust, golden,
        "Rust schema differs from the frozen Python golden file"
    );
}

#[test]
fn three_runs_keep_the_schema_stable() {
    let target = scratch_dir().join("repeat.db");
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", target.display()));
    }
    let (conn, _) = open_and_migrate(&target).expect("first run");
    let first = strip_source(&dump_schema(&conn, "").expect("dump 1"));

    let second_report = migrate(&conn).expect("second run");
    let second = strip_source(&dump_schema(&conn, "").expect("dump 2"));
    let third_report = migrate(&conn).expect("third run");
    let third = strip_source(&dump_schema(&conn, "").expect("dump 3"));

    assert_eq!(first, second, "run 2 changed the schema");
    assert_eq!(second, third, "run 3 changed the schema");
    assert_eq!(second_report.tolerated, 37);
    assert_eq!(third_report.tolerated, 37);
    assert_eq!(
        second_report.applied, 1,
        "only the tags backfill, which finds no rows"
    );
}

#[test]
fn legacy_databases_match_python_golden() {
    let cases = [
        ("legacy/legacy_2_4_0.db", "golden/legacy_2_4_0.schema.txt"),
        ("legacy/legacy_3_0.db", "golden/legacy_3_0.schema.txt"),
        ("legacy/legacy_3_0_1.db", "golden/legacy_3_0_1.schema.txt"),
        (
            "legacy/legacy_pre_plugin_deleted.db",
            "golden/legacy_pre_plugin_deleted.schema.txt",
        ),
    ];
    for (database, golden) in cases {
        let name = Path::new(database)
            .file_name()
            .expect("file name")
            .to_string_lossy()
            .into_owned();
        let target = scratch_copy(database, &name);
        let (conn, report) = open_and_migrate(&target).expect("migration");

        let golden_text = strip_source(&read_text(golden));
        let first = strip_source(&dump_schema(&conn, "").expect("dump"));
        assert_eq!(first, golden_text, "{database} differs from {golden}");

        // Re-running on a migrated legacy database must not change anything.
        let second_report = migrate(&conn).expect("second run");
        let second = strip_source(&dump_schema(&conn, "").expect("dump"));
        assert_eq!(first, second, "{database}: second run changed the schema");
        assert_eq!(
            second_report.tolerated, 37,
            "{database}: re-run must tolerate exactly the 36+1 duplicate ALTERs"
        );
        assert!(
            report.tolerated >= 1,
            "{database}: the first run had something to tolerate"
        );
    }
}

#[test]
fn legacy_migration_keeps_rows_and_backfills_tag_dates() {
    // DIFF-050: Python leaves these NULL because the column already exists.
    let target = scratch_copy("legacy/legacy_2_4_0.db", "rows.db");
    let (conn, _) = open_and_migrate(&target).expect("migration");

    let movies: i64 = conn
        .query_row("SELECT COUNT(*) FROM movies", [], |row| row.get(0))
        .expect("count movies");
    assert_eq!(movies, 2, "rows must survive the migration");

    let nulls: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM tags WHERE created_at IS NULL",
            [],
            |row| row.get(0),
        )
        .expect("count tags");
    assert_eq!(nulls, 0, "every tag has a date after the migration");

    let dates = "SELECT group_concat(created_at) FROM tags";
    let read = |conn: &rusqlite::Connection| -> String {
        conn.query_row(dates, [], |row| row.get(0)).expect("dates")
    };
    conn.execute_batch("UPDATE tags SET created_at='2020-01-02 03:04:05'")
        .expect("older dates");
    let before = read(&conn);
    migrate(&conn).expect("second run");
    assert_eq!(read(&conn), before, "existing dates are kept");
}

#[test]
fn connection_parameters_match_data_compat_section_1() {
    let target = scratch_dir().join("pragmas.db");
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", target.display()));
    }
    let (conn, _) = open_and_migrate(&target).expect("migration");

    let journal: String = conn
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .expect("journal_mode");
    assert_eq!(journal.to_lowercase(), "wal");

    let foreign_keys: i64 = conn
        .pragma_query_value(None, "foreign_keys", |row| row.get(0))
        .expect("foreign_keys");
    assert_eq!(foreign_keys, 1);

    let busy_timeout: i64 = conn
        .pragma_query_value(None, "busy_timeout", |row| row.get(0))
        .expect("busy_timeout");
    assert_eq!(busy_timeout, 5000);

    // `configure_connection` is idempotent.
    configure_connection(&conn).expect("re-configure");
}

fn strip_source(dump: &str) -> String {
    dump.lines()
        .filter(|line| !line.starts_with("# source:"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn pre_2_4_0_database_fails_exactly_like_python() {
    // No commit in the repository is older than v2.4.0, but a database created
    // by a *pre-release* build could lack `created_at`. SQLite refuses a
    // non-constant DEFAULT on a populated table, and Python does **not**
    // tolerate that error (`_is_expected_migration_error` only matches
    // "duplicate column name" and three "no such table:" strings), so
    // `init_schema()` raises and startup aborts. Reproduced here against
    // python3.11 / SQLite 3.50.4:
    //   sqlite3.OperationalError: Cannot add a column with non-constant default
    //   at migrations.py:61, "Database migration failed: ALTER TABLE movies ADD
    //   COLUMN created_at TEXT DEFAULT (datetime('now'))"
    let target = scratch_dir().join("pre_2_4_0.db");
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", target.display()));
    }
    {
        let conn = rusqlite::Connection::open(&target).expect("db");
        conn.execute_batch(
            "CREATE TABLE movies (id INTEGER PRIMARY KEY AUTOINCREMENT, path TEXT UNIQUE NOT NULL, code TEXT NOT NULL);
             INSERT INTO movies (path, code) VALUES ('/m/a.mkv', 'A-1');",
        )
        .expect("legacy schema");
    }

    let error = mt_store::migrate::open_and_migrate(&target).expect_err("must abort");
    assert_eq!(error.step, mt_store::migrate::MigrationStep::MovieColumns);
    assert_eq!(
        error.statement, "ALTER TABLE movies ADD COLUMN created_at TEXT DEFAULT (datetime('now'))",
        "the failing statement must be reported verbatim"
    );
    assert!(
        error.source.to_string().contains("non-constant default"),
        "unexpected message: {}",
        error.source
    );
    assert!(
        !mt_store::migrate::is_expected_migration_error(&error.source),
        "this error must not be swallowed"
    );
}
