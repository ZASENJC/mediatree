//! Port of `backend/app/db/migrations.py:init_schema()`.
//!
//! The port is deliberately literal. `docs/rust-refactor/05-data-compat.md` §1
//! freezes the schema of `data/browser.db`: the Rust side may only run the same
//! idempotent statements Python runs, in the same order, tolerating the same
//! errors. No table, column, index or trigger may be added.
//!
//! Order matters and is not negotiable:
//!
//! 1. `ALTER TABLE movies ADD COLUMN …` (36 statements), each tolerated when it
//!    fails with one of the messages in [`is_expected_migration_error`];
//! 2. `ALTER TABLE tags ADD COLUMN created_at TEXT` + the `UPDATE` backfill,
//!    both inside a single `try` in Python — see [`TAGS_COLUMNS_MIGRATION`];
//! 3. the `CREATE TABLE/INDEX IF NOT EXISTS` script.
//!
//! Nothing here reads `movies` rows. The one-time `media_root = ''` cleanup that
//! Python performs at startup (`main.py:83`, DIFF-009) lives in
//! [`crate::migrate::media_root_cleanup`] because it is a data migration, not a
//! schema migration; see that module for the marker design.

use rusqlite::{Connection, Error as SqliteError, ErrorCode};

/// Outcome counters for one [`migrate`] run.
///
/// The numbers are not part of any contract; they exist so that tests (and,
/// later, `mt-host` startup logs) can prove that a second run is a no-op rather
/// than silently succeeding for the wrong reason.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct MigrationReport {
    /// `ALTER`/`UPDATE` statements that executed successfully.
    pub applied: u32,
    /// `ALTER`/`UPDATE` statements skipped by the tolerance rule.
    pub tolerated: u32,
    /// Whether the final `executescript` equivalent ran.
    pub schema_script: bool,
}

/// Error raised when `init_schema` meets a failure it must not swallow.
///
/// Python logs the statement and re-raises the original exception; we keep the
/// statement so the host can do the same (`logger.exception("Database
/// migration failed: %s", mig)`).
#[derive(Debug)]
pub struct MigrationError {
    /// The exact statement that failed.
    pub statement: String,
    /// Which step of `init_schema` failed.
    pub step: MigrationStep,
    /// The underlying SQLite error.
    pub source: SqliteError,
}

/// Where in `init_schema` a [`MigrationError`] came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigrationStep {
    /// The `for mig in migrations:` loop (`migrations.py:59-66`).
    MovieColumns,
    /// The `try:` around `tags.created_at` (`migrations.py:68-75`).
    TagsColumns,
    /// The `executescript` payload (`migrations.py:77-233`).
    SchemaScript,
}

impl std::fmt::Display for MigrationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "database migration failed ({:?}): {}: {}",
            self.step, self.source, self.statement
        )
    }
}

impl std::error::Error for MigrationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// Mirrors `migrations.py:6-15`:
///
/// ```python
/// def _is_expected_migration_error(exc: Exception) -> bool:
///     if not isinstance(exc, sqlite3.OperationalError):
///         return False
///     message = str(exc).lower()
///     return (
///         "duplicate column name" in message
///         or "no such table: movies" in message
///         or "no such table: tags" in message
///         or "no such table: scraper_plugins" in message
///     )
/// ```
///
/// Two independent conditions, both required:
///
/// 1. **The exception class must be `sqlite3.OperationalError`.** That is not
///    the same as "any SQLite error": CPython maps the *primary* result code
///    (`Modules/_sqlite/util.c:get_exception_class`) to
///    `OperationalError` for `SQLITE_ERROR`, `SQLITE_PERM`, `SQLITE_ABORT`,
///    `SQLITE_BUSY`, `SQLITE_LOCKED`, `SQLITE_READONLY`, `SQLITE_INTERRUPT`,
///    `SQLITE_IOERR`, `SQLITE_FULL`, `SQLITE_CANTOPEN`, `SQLITE_PROTOCOL`,
///    `SQLITE_EMPTY` and `SQLITE_SCHEMA`; `SQLITE_CONSTRAINT`/`SQLITE_MISMATCH`
///    become `IntegrityError`, `SQLITE_CORRUPT`/anything else becomes
///    `DatabaseError`, `SQLITE_TOOBIG` becomes `DataError`. So an
///    `SQLITE_CONSTRAINT` whose message happened to contain "duplicate column
///    name" would **not** be tolerated in Python, and must not be here either.
///    The [`SqliteError::SqliteFailure`] variant carries the same `ErrorCode`
///    enum that CPython branches on.
/// 2. **The lower-cased message must contain one of four substrings.**
///    `duplicate column name` (no trailing `:`), and three *table-specific*
///    `no such table:` strings. `no such table: categories` is **not**
///    tolerated — a typo in a table name must still abort startup.
///
/// Note what is *not* checked: the extended error code. `duplicate column
/// name:` arrives as `SQLITE_ERROR` (primary code 1, see
/// `sqlite3.OperationalError.sqlite_errorcode == 1`), not as a dedicated code.
#[must_use]
pub fn is_expected_migration_error(error: &SqliteError) -> bool {
    let SqliteError::SqliteFailure(err, _) = error else {
        return false;
    };
    if !is_python_operational_error(err.code) {
        return false;
    }
    let message = error.to_string().to_lowercase();
    message.contains("duplicate column name")
        || message.contains("no such table: movies")
        || message.contains("no such table: tags")
        || message.contains("no such table: scraper_plugins")
}

/// The subset of `libsqlite3_sys::ErrorCode` that CPython raises as
/// `sqlite3.OperationalError` (`Modules/_sqlite/util.c`).
fn is_python_operational_error(code: ErrorCode) -> bool {
    matches!(
        code,
        ErrorCode::Unknown // SQLITE_ERROR
            | ErrorCode::PermissionDenied // SQLITE_PERM
            | ErrorCode::OperationAborted // SQLITE_ABORT
            | ErrorCode::DatabaseBusy // SQLITE_BUSY
            | ErrorCode::DatabaseLocked // SQLITE_LOCKED
            | ErrorCode::ReadOnly // SQLITE_READONLY
            | ErrorCode::OperationInterrupted // SQLITE_INTERRUPT
            | ErrorCode::SystemIoFailure // SQLITE_IOERR
            | ErrorCode::DiskFull // SQLITE_FULL
            | ErrorCode::CannotOpen // SQLITE_CANTOPEN
            | ErrorCode::FileLockingProtocolFailed // SQLITE_PROTOCOL
            | ErrorCode::SchemaChanged // SQLITE_SCHEMA
    )
}

/// Runs `init_schema()` against an already-configured connection.
///
/// The connection must already carry the parameters from
/// `docs/rust-refactor/05-data-compat.md` §1 (`journal_mode=WAL`,
/// `foreign_keys=ON`, `busy_timeout=5000`); see [`open_and_migrate`] for the
/// helper that does exactly that.
///
/// The function is idempotent: running it on a database that is already at the
/// current schema executes 36 failing `ALTER`s, one failing `ALTER` whose
/// `UPDATE` backfill is skipped, and then 21 no-op `CREATE … IF NOT EXISTS`
/// statements.
///
/// # Errors
///
/// Returns [`MigrationError`] when a statement fails with an error that
/// [`is_expected_migration_error`] does not tolerate. Every other failure is
/// recorded in [`MigrationReport::tolerated`].
pub fn migrate(conn: &Connection) -> Result<MigrationReport, MigrationError> {
    let mut report = MigrationReport::default();

    // Step 1: migrations.py:59-66.
    for statement in MOVIES_COLUMN_ALTERS {
        match conn.execute_batch(statement) {
            Ok(()) => report.applied += 1,
            Err(error) if is_expected_migration_error(&error) => report.tolerated += 1,
            Err(source) => {
                return Err(MigrationError {
                    statement: (*statement).to_owned(),
                    step: MigrationStep::MovieColumns,
                    source,
                });
            }
        }
    }

    // Step 2: migrations.py:68-75. Both statements live in one `try`, so a
    // failing ALTER skips the backfill (see TAGS_COLUMNS_MIGRATION).
    for statement in TAGS_COLUMNS_MIGRATION {
        match conn.execute_batch(statement) {
            Ok(()) => report.applied += 1,
            Err(error) if is_expected_migration_error(&error) => {
                report.tolerated += 1;
                break;
            }
            Err(source) => {
                return Err(MigrationError {
                    statement: (*statement).to_owned(),
                    step: MigrationStep::TagsColumns,
                    source,
                });
            }
        }
    }

    // Step 3: migrations.py:77-233.
    if let Err(source) = conn.execute_batch(SCHEMA_SCRIPT) {
        return Err(MigrationError {
            statement: SCHEMA_SCRIPT_REF.to_owned(),
            step: MigrationStep::SchemaScript,
            source,
        });
    }
    report.schema_script = true;

    Ok(report)
}

/// Opens (and creates) a database with the connection parameters from
/// `docs/rust-refactor/05-data-compat.md` §1 and runs [`migrate`].
///
/// `journal_mode=WAL`, `foreign_keys=ON` and `busy_timeout=5000` match
/// `database.py:77-80`. They are set through `PRAGMA` before the first
/// statement, exactly like `get_db_pool()` does, because the migration script
/// itself does not touch them.
///
/// # Errors
///
/// Returns [`MigrationError`] with [`MigrationStep::SchemaScript`] if the
/// connection or the `PRAGMA` calls fail (the statement field then holds the
/// failing PRAGMA text).
pub fn open_and_migrate(
    path: &std::path::Path,
) -> Result<(Connection, MigrationReport), MigrationError> {
    let conn = Connection::open(path).map_err(|source| MigrationError {
        statement: format!("open {}", path.display()),
        step: MigrationStep::SchemaScript,
        source,
    })?;
    configure_connection(&conn).map_err(|source| MigrationError {
        statement: "PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON; PRAGMA busy_timeout=5000"
            .to_owned(),
        step: MigrationStep::SchemaScript,
        source,
    })?;
    let report = migrate(&conn)?;
    Ok((conn, report))
}

/// Applies the connection parameters required by `05-data-compat.md` §1.
///
/// `journal_mode` returns a row, so it goes through `pragma_update_and_check`
/// (a bare `execute` on a row-returning PRAGMA is an error in rusqlite).
///
/// # Errors
///
/// Returns the underlying [`SqliteError`] when a `PRAGMA` fails.
pub fn configure_connection(conn: &Connection) -> Result<(), SqliteError> {
    conn.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get::<_, String>(0))?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "busy_timeout", 5000)?;
    Ok(())
}

pub mod media_root_cleanup;

// BEGIN GENERATED: from backend/app/db/migrations.py by tools/extract_sql_from_python.py
// Baseline commit: 7975fff6be395f3505728a189ac67b1c86ff1b74
// Statement count: 36 ALTERs, 2 tags statements

/// `migrations.py:21-58` — one entry per `ALTER TABLE`, in source order.
///
/// Every statement is executed as-is; failures that match
/// [`is_expected_migration_error`] are tolerated exactly like Python's
/// `except Exception` block.
pub const MOVIES_COLUMN_ALTERS: &[&str] = &[
    "ALTER TABLE movies ADD COLUMN media_root TEXT DEFAULT ''",
    "ALTER TABLE movies ADD COLUMN created_at TEXT DEFAULT (datetime('now'))",
    "ALTER TABLE movies ADD COLUMN updated_at TEXT DEFAULT (datetime('now'))",
    "ALTER TABLE movies ADD COLUMN local_metadata TEXT DEFAULT '{}'",
    "ALTER TABLE movies ADD COLUMN tmdb_id INTEGER",
    "ALTER TABLE movies ADD COLUMN tmdb_type TEXT",
    "ALTER TABLE movies ADD COLUMN tmdb_season INTEGER",
    "ALTER TABLE movies ADD COLUMN tmdb_episode INTEGER",
    "ALTER TABLE movies ADD COLUMN episode_title TEXT",
    "ALTER TABLE movies ADD COLUMN episode_overview TEXT",
    "ALTER TABLE movies ADD COLUMN episode_still TEXT",
    "ALTER TABLE movies ADD COLUMN episode_still_local TEXT",
    "ALTER TABLE movies ADD COLUMN clean_title TEXT",
    "ALTER TABLE movies ADD COLUMN episode_number INTEGER",
    "ALTER TABLE movies ADD COLUMN display_title TEXT",
    "ALTER TABLE movies ADD COLUMN external_audio_tracks TEXT DEFAULT '[]'",
    "ALTER TABLE movies ADD COLUMN \"cast\" TEXT DEFAULT '[]'",
    "ALTER TABLE movies ADD COLUMN crew TEXT DEFAULT '[]'",
    "ALTER TABLE movies ADD COLUMN scraper_source TEXT",
    "ALTER TABLE movies ADD COLUMN source_id TEXT",
    "ALTER TABLE movies ADD COLUMN bangumi_id TEXT",
    "ALTER TABLE movies ADD COLUMN javdb_id TEXT",
    "ALTER TABLE movies ADD COLUMN original_title TEXT",
    "ALTER TABLE movies ADD COLUMN overview TEXT",
    "ALTER TABLE movies ADD COLUMN scraper_raw TEXT",
    "ALTER TABLE movies ADD COLUMN pending_review INTEGER DEFAULT 0",
    "ALTER TABLE movies ADD COLUMN review_candidates TEXT",
    "ALTER TABLE movies ADD COLUMN genre TEXT",
    "ALTER TABLE movies ADD COLUMN keywords TEXT",
    "ALTER TABLE movies ADD COLUMN studios TEXT",
    "ALTER TABLE movies ADD COLUMN tagline TEXT",
    "ALTER TABLE movies ADD COLUMN status TEXT",
    "ALTER TABLE movies ADD COLUMN content_rating TEXT",
    "ALTER TABLE movies ADD COLUMN content_role TEXT DEFAULT 'main'",
    "ALTER TABLE movies ADD COLUMN special_parent_levels TEXT",
    "ALTER TABLE scraper_plugins ADD COLUMN deleted INTEGER DEFAULT 0",
];

/// `migrations.py:69-70` — the pair guarded by a single `try` block.
///
/// Python semantics (read them carefully, the port depends on it): when the
/// `ALTER` fails, the `UPDATE` backfill is **not** attempted, because both
/// statements share one `try`. A database that already has the column
/// therefore keeps its NULL `created_at` values forever.
pub const TAGS_COLUMNS_MIGRATION: &[&str] = &[
    "ALTER TABLE tags ADD COLUMN created_at TEXT",
    "UPDATE tags SET created_at = datetime('now') WHERE created_at IS NULL",
];

/// `migrations.py:77-232` — the `executescript` payload, byte for byte.
///
/// The text is preserved verbatim (including indentation) because SQLite
/// stores the original statement text in `sqlite_master`, and D1 requires the
/// exported schema to be byte-identical to Python's.
pub const SCHEMA_SCRIPT: &str = r#"
        CREATE TABLE IF NOT EXISTS movies (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            path TEXT UNIQUE NOT NULL,
            code TEXT NOT NULL,
            title TEXT,
            actress TEXT,
            release_date TEXT,
            duration INTEGER,
            cover_local TEXT,
            cover_remote TEXT,
            fanart_local TEXT,
            javdb_url TEXT,
            javdb_score REAL,
            javdb_likes INTEGER,
            javdb_thumbnails TEXT,
            folder_levels TEXT,
            local_metadata TEXT DEFAULT '{}',
            tmdb_id INTEGER,
            tmdb_type TEXT,
            tmdb_season INTEGER,
            tmdb_episode INTEGER,
            episode_title TEXT,
            episode_overview TEXT,
            episode_still TEXT,
            episode_still_local TEXT,
            clean_title TEXT,
            episode_number INTEGER,
            display_title TEXT,
            external_audio_tracks TEXT DEFAULT '[]',
            "cast" TEXT DEFAULT '[]',
            crew TEXT DEFAULT '[]',
            scraper_source TEXT,
            source_id TEXT,
            bangumi_id TEXT,
            javdb_id TEXT,
            original_title TEXT,
            overview TEXT,
            scraper_raw TEXT,
            pending_review INTEGER DEFAULT 0,
            review_candidates TEXT,
            genre TEXT,
            keywords TEXT,
            studios TEXT,
            tagline TEXT,
            status TEXT,
            content_rating TEXT,
            content_role TEXT DEFAULT 'main',
            special_parent_levels TEXT,
            media_root TEXT DEFAULT '',
            created_at TEXT DEFAULT (datetime('now')),
            updated_at TEXT DEFAULT (datetime('now'))
        );

        CREATE INDEX IF NOT EXISTS idx_movies_code ON movies(code);
        CREATE INDEX IF NOT EXISTS idx_movies_path ON movies(path);
        CREATE INDEX IF NOT EXISTS idx_movies_folder ON movies(folder_levels);
        CREATE INDEX IF NOT EXISTS idx_movies_media_root ON movies(media_root);
        CREATE INDEX IF NOT EXISTS idx_movies_content_role ON movies(content_role);
        CREATE INDEX IF NOT EXISTS idx_movies_special_parent ON movies(media_root, special_parent_levels);

        CREATE TABLE IF NOT EXISTS javdb_cache (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            code TEXT UNIQUE NOT NULL,
            data TEXT NOT NULL,
            fetched_at TEXT DEFAULT (datetime('now'))
        );

        CREATE INDEX IF NOT EXISTS idx_javdb_cache_code ON javdb_cache(code);

        CREATE TABLE IF NOT EXISTS categories (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL,
            movie_ids TEXT DEFAULT '[]',
            created_at TEXT DEFAULT (datetime('now'))
        );

        CREATE TABLE IF NOT EXISTS tags (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            movie_id INTEGER NOT NULL,
            tag TEXT NOT NULL,
            created_at TEXT,
            FOREIGN KEY (movie_id) REFERENCES movies(id) ON DELETE CASCADE,
            UNIQUE(movie_id, tag)
        );

        CREATE INDEX IF NOT EXISTS idx_tags_movie ON tags(movie_id);

        CREATE TABLE IF NOT EXISTS config (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS library_passwords (
            media_root TEXT PRIMARY KEY,
            password_hash TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS library_settings (
            media_root TEXT PRIMARY KEY,
            scraper TEXT DEFAULT 'auto',
            tmdb_key TEXT DEFAULT '',
            password_hash TEXT,
            enabled INTEGER DEFAULT 1
        );

        CREATE TABLE IF NOT EXISTS folder_special_settings (
            media_root TEXT NOT NULL,
            folder_levels TEXT NOT NULL,
            show_specials INTEGER DEFAULT 0,
            updated_at TEXT DEFAULT (datetime('now')),
            PRIMARY KEY (media_root, folder_levels)
        );

        CREATE TABLE IF NOT EXISTS scraper_cache (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            source TEXT NOT NULL,
            query TEXT NOT NULL,
            data TEXT NOT NULL,
            fetched_at TEXT DEFAULT (datetime('now')),
            UNIQUE(source, query)
        );

        CREATE INDEX IF NOT EXISTS idx_scraper_cache_query ON scraper_cache(source, query);

        CREATE TABLE IF NOT EXISTS scraper_plugins (
            name TEXT PRIMARY KEY,
            version TEXT NOT NULL,
            label TEXT NOT NULL,
            description TEXT DEFAULT '',
            supported_media_types TEXT DEFAULT '[]',
            entrypoint TEXT NOT NULL,
            class_name TEXT NOT NULL,
            installed_path TEXT NOT NULL,
            enabled INTEGER DEFAULT 0,
            builtin INTEGER DEFAULT 0,
            deleted INTEGER DEFAULT 0,
            installed_at TEXT DEFAULT (datetime('now')),
            updated_at TEXT DEFAULT (datetime('now')),
            error TEXT
        );

        CREATE TABLE IF NOT EXISTS user_data (
            user_id TEXT NOT NULL,
            item_id TEXT NOT NULL,
            playback_position_ticks INTEGER DEFAULT 0,
            play_count INTEGER DEFAULT 0,
            is_favorite INTEGER DEFAULT 0,
            played INTEGER DEFAULT 0,
            last_played_date TEXT,
            updated_at TEXT DEFAULT (datetime('now')),
            PRIMARY KEY (user_id, item_id)
        );

        CREATE INDEX IF NOT EXISTS idx_user_data_item ON user_data(item_id);
    "#;

/// Human-readable label used in error reports for the script step.
pub const SCHEMA_SCRIPT_REF: &str = "schema script (CREATE TABLE/INDEX IF NOT EXISTS)";
// END GENERATED

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migrate::media_root_cleanup as cleanup;

    fn setup() -> Connection {
        let conn = Connection::open_in_memory().expect("in-memory database");
        configure_connection(&conn).expect("connection parameters");
        conn
    }

    /// sqlite_master dump, the same ordering the acceptance command uses.
    fn schema_dump(conn: &Connection) -> Vec<(String, String, Option<String>)> {
        let mut stmt = conn
            .prepare("SELECT type, name, sql FROM sqlite_master ORDER BY type, name")
            .expect("prepare schema query");
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })
            .expect("query schema");
        rows.collect::<Result<Vec<_>, _>>().expect("rows")
    }

    #[test]
    fn empty_database_matches_python_schema() {
        let conn = setup();
        let report = migrate(&conn).expect("first migration");
        // Python runs the ALTERs before the CREATE script, so on an empty
        // database every one of them fails with "no such table: movies"/"tags"
        // and is swallowed: 36 + 1.
        assert_eq!(report.tolerated, 37);
        assert_eq!(report.applied, 0);

        let dump = schema_dump(&conn);
        // 11 tables (10 created here + sqlite_sequence), 21 indexes
        // (10 explicit + 11 implicit autoindexes), see schema_dump.txt.
        let tables: Vec<&str> = dump
            .iter()
            .filter(|(kind, _, _)| kind == "table")
            .map(|(_, name, _)| name.as_str())
            .collect();
        assert_eq!(
            tables,
            vec![
                "categories",
                "config",
                "folder_special_settings",
                "javdb_cache",
                "library_passwords",
                "library_settings",
                "movies",
                "scraper_cache",
                "scraper_plugins",
                "sqlite_sequence",
                "tags",
                "user_data",
            ]
        );
    }

    #[test]
    fn repeated_runs_are_noops() {
        let conn = setup();
        let first = migrate(&conn).expect("run 1");
        let dump1 = schema_dump(&conn);
        let second = migrate(&conn).expect("run 2");
        let dump2 = schema_dump(&conn);
        let third = migrate(&conn).expect("run 3");
        let dump3 = schema_dump(&conn);

        assert_eq!(dump1, dump2);
        assert_eq!(dump2, dump3);
        assert_eq!(second.tolerated, 37, "36 movie alters + tags alter");
        assert_eq!(third.tolerated, 37);
        // The tags `ALTER` fails with "duplicate column name", which skips the
        // `UPDATE … WHERE created_at IS NULL` backfill — same single `try` in
        // Python, so a re-run applies nothing.
        assert_eq!(second.applied, 0);
        assert_eq!(first.schema_script, second.schema_script);
    }

    /// `movie_root=''` legacy rows are deleted once, and only once.
    #[test]
    fn media_root_cleanup_is_one_shot() {
        let conn = setup();
        migrate(&conn).expect("schema");
        conn.execute_batch(
            "INSERT INTO movies (path, code, media_root) VALUES ('/m/a.mkv', 'A-1', '');
             INSERT INTO movies (path, code, media_root) VALUES ('/m/b.mkv', 'B-1', '/m');",
        )
        .expect("seed movies");

        let runtime = Connection::open_in_memory().expect("runtime db");
        let ledger = cleanup::RuntimeDb::open(&runtime).expect("runtime ledger");

        let first = cleanup::run_once(&conn, &ledger).expect("first cleanup");
        assert!(first.ran);
        let remaining: i64 = conn
            .query_row("SELECT COUNT(*) FROM movies", [], |row| row.get(0))
            .expect("count");
        assert_eq!(remaining, 1);

        // A row that appears afterwards is *not* removed: DIFF-009 is one-shot.
        conn.execute_batch(
            "INSERT INTO movies (path, code, media_root) VALUES ('/m/c.mkv', 'C-1', '')",
        )
        .expect("legacy row reappears");
        let second = cleanup::run_once(&conn, &ledger).expect("second cleanup");
        assert!(!second.ran);
        let remaining: i64 = conn
            .query_row("SELECT COUNT(*) FROM movies", [], |row| row.get(0))
            .expect("count");
        assert_eq!(remaining, 2, "the one-shot marker stops the second run");
    }

    #[test]
    fn media_root_cleanup_leaves_non_empty_roots_alone() {
        let conn = setup();
        migrate(&conn).expect("schema");
        conn.execute_batch(
            "INSERT INTO movies (path, code, media_root) VALUES ('/m/a.mkv', 'A-1', '/m');
             INSERT INTO movies (path, code, media_root) VALUES ('/m/b.mkv', 'B-1', NULL);",
        )
        .expect("seed");

        let runtime = Connection::open_in_memory().expect("runtime db");
        let ledger = cleanup::RuntimeDb::open(&runtime).expect("runtime ledger");
        let report = cleanup::run_once(&conn, &ledger).expect("cleanup");
        assert!(report.ran);
        let remaining: i64 = conn
            .query_row("SELECT COUNT(*) FROM movies", [], |row| row.get(0))
            .expect("count");
        assert_eq!(
            remaining, 2,
            "NULL is not '' in SQL: `= ''` never matches NULL"
        );
    }
}
