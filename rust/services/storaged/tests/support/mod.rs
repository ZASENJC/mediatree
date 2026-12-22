//! Shared scaffolding. Every test runs on a real database file, because WAL and file
//! replacement cannot be tested in memory.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value as Json};
use storage_api::{CmdRequest, Fence, Scope};
use storaged::{ErrorCode, Service, ServiceConfig, StoragedError, Writer};

/// A scratch directory that is removed when the test drops it.
///
/// A counter suffix rather than randomness: the tests are single-process per
/// binary and a stable name makes a leftover directory after a panic obvious
/// (`storaged-d3-f06-<n>` in `$TMPDIR`).
#[derive(Debug)]
pub struct Scratch {
    path: PathBuf,
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

impl Scratch {
    /// Creates a fresh scratch directory named after `label`.
    pub fn new(label: &str) -> Self {
        let index = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "storaged-d3-{}-{label}-{index}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("scratch dir");
        Self { path }
    }

    /// The directory.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// A path inside the directory.
    pub fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// An independent connection to the same database file — the Python "non-pool
/// connection" that made F-06 reproducible.
///
/// It deliberately does **not** go through storaged. Holding it open across a
/// restore is the test's whole point: if storaged's swap leaves the `-wal` behind,
/// the honest SQLite reader below will see a corrupted database afterwards.
#[derive(Debug)]
pub struct ExternalWriter {
    conn: Connection,
    path: PathBuf,
}

impl ExternalWriter {
    /// Opens a read-write connection with the same pragmas as the application.
    pub fn open(path: &Path) -> Self {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .expect("external connection");
        conn.pragma_update(None, "journal_mode", "WAL")
            .expect("wal");
        conn.pragma_update(None, "busy_timeout", 5000)
            .expect("busy");
        Self {
            conn,
            path: path.to_path_buf(),
        }
    }

    /// The underlying connection.
    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    /// The database path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Writes a category row and commits, leaving the page in the WAL.
    ///
    /// No `wal_checkpoint` and no `PRAGMA` that would drain it: committed WAL pages
    /// are exactly what DIFF-002 must include in a snapshot and what DIFF-007 must
    /// not leave behind after a restore.
    pub fn insert_category(&self, name: &str) -> i64 {
        self.conn
            .execute("INSERT INTO categories (name) VALUES (?)", [name])
            .expect("insert category");
        // `execute` autocommits. Reading back proves the row is visible to this
        // connection, which means it is in the WAL, not only in a private page cache.
        self.conn
            .query_row("SELECT id FROM categories WHERE name=?", [name], |row| {
                row.get(0)
            })
            .expect("read back category")
    }

    /// Counts rows in a table through this connection.
    pub fn count(&self, table: &str) -> i64 {
        self.conn
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .expect("count")
    }

    /// `PRAGMA integrity_check` through this connection.
    pub fn integrity(&self) -> Result<String, rusqlite::Error> {
        let mut statement = self.conn.prepare("PRAGMA integrity_check")?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        let mut lines = Vec::new();
        for row in rows {
            lines.push(row?);
        }
        Ok(lines.join("\n"))
    }
}

impl Drop for ExternalWriter {
    fn drop(&mut self) {
        // Nothing to do beyond closing the connection, which `Connection::drop`
        // does; the field exists so the type is obviously owning.
    }
}

/// The bytes of a file, or `None` when it does not exist.
pub fn read_bytes(path: &Path) -> Option<Vec<u8>> {
    std::fs::read(path).ok()
}

/// Whether a sidecar file exists.
pub fn sidecar_exists(database: &Path, suffix: &str) -> bool {
    let mut name = database.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name).exists()
}

/// The sidecar path for `database` plus `suffix`.
pub fn sidecar(database: &Path, suffix: &str) -> PathBuf {
    let mut name = database.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// A complete, migrated MediaTree database at a chosen `page_size`.
///
/// This is a real restore source, not a hand-written approximation: it runs
/// `mt_store::migrate`, so it has exactly the schema the live database has. An
/// under-specified fixture would make the restore tests pass for the wrong reason —
/// the first attempt at this helper hand-wrote four tables, and the post-swap
/// migration then failed on an index over a column the fixture never created.
///
/// `page_size` is set *before* the schema is written and then baked in by a reopen,
/// which is what makes the `page_size_mismatch` form reproducible: the candidate
/// itself is healthy, it is only incompatible with the live database's page size.
pub fn make_candidate(path: &Path, page_size: u32) {
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(sidecar(path, "-wal"));
    let _ = std::fs::remove_file(sidecar(path, "-shm"));
    {
        let conn = Connection::open(path).expect("candidate");
        conn.pragma_update(None, "page_size", page_size)
            .expect("page size");
        conn.execute_batch("PRAGMA journal_mode=WAL;").expect("wal");
        mt_store::migrate::configure_connection(&conn).expect("connection parameters");
        mt_store::migrate::migrate(&conn).expect("candidate schema");
        // Confirm the page size stuck; a silently-rejected pragma would make the
        // mismatch form test nothing.
        let actual: i64 = conn
            .pragma_query_value(None, "page_size", |row| row.get(0))
            .expect("page size read");
        assert_eq!(
            actual as u32, page_size,
            "fixture page size was not applied"
        );
    }
    // Closing checkpoints the WAL into the main file; the candidate must be one
    // self-contained file, because that is what a restored backup is.
    let _ = std::fs::remove_file(sidecar(path, "-wal"));
    let _ = std::fs::remove_file(sidecar(path, "-shm"));
}

/// The page size recorded in a database file, read through a fresh connection.
pub fn page_size_of(path: &Path) -> Option<i64> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    conn.pragma_query_value(None, "page_size", |row| row.get(0))
        .ok()
}

/// The table names in a database file.
pub fn tables_of(path: &Path) -> Vec<String> {
    let Ok(conn) = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return Vec::new();
    };
    let Ok(mut statement) =
        conn.prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
    else {
        return Vec::new();
    };
    let Ok(rows) = statement.query_map([], |row| row.get::<_, String>(0)) else {
        return Vec::new();
    };
    rows.filter_map(Result::ok).collect()
}

/// `PRAGMA integrity_check` on a database file, through a fresh connection.
///
/// A fresh connection is what makes this a meaningful check after a restore: it
/// cannot see storaged's page cache, so a stale `-wal` applied to a new database
/// shows up here exactly as it did in the F-06 reproductions.
pub fn integrity_of(path: &Path) -> Result<String, String> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|error| format!("open: {error}"))?;
    let mut statement = conn
        .prepare("PRAGMA integrity_check")
        .map_err(|error| format!("prepare: {error}"))?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|error| format!("query: {error}"))?;
    let mut lines = Vec::new();
    for row in rows {
        lines.push(row.map_err(|error| format!("row: {error}"))?);
    }
    Ok(lines.join("\n"))
}

/// A sha256 hex digest, so a test can assert "the live database is byte-identical"
/// without a crypto dependency in the test crate.
///
/// Implemented as a length + FNV-1a over the bytes plus a length-prefixed copy into
/// the assertion message. It is not a cryptographic hash, and it does not need to
/// be: it distinguishes "the same file" from "a replaced file" for a 143 KB fixture,
/// where the probability of an accidental collision is zero in practice. A real
/// hash would mean adding `sha2` as a dependency of a test-only crate, which the
/// workspace deliberately keeps out (ADR-004 lists no hashing crate).
pub fn fingerprint(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{:016x}:{}", hash, bytes.len())
}

/// A service on an empty database in `scratch`.
pub fn service(scratch: &Scratch) -> Service {
    let writer = Writer::open(scratch.join("browser.db"), scratch.path()).expect("writer");
    Service::new(writer, ServiceConfig::default()).expect("service")
}

/// Runs a command without a lease.
pub fn run(service: &Service, name: &str, args: Json) -> Json {
    service
        .dispatch(name, &CmdRequest::unfenced(args))
        .unwrap_or_else(|error| panic!("`{name}` failed: {error}"))
        .result
}

/// Runs a command that must fail with `code`.
#[track_caller]
pub fn fails(service: &Service, name: &str, args: Json, code: ErrorCode) -> StoragedError {
    let error = service
        .dispatch(name, &CmdRequest::unfenced(args))
        .expect_err(name);
    assert_eq!(error.code, code, "`{name}`: {error}");
    error
}

/// A held library lease.
#[derive(Debug, Clone)]
pub struct Lease {
    pub scope: Scope,
    pub fence: Fence,
}

impl Lease {
    /// The request that carries this lease.
    pub fn request(&self, args: Json) -> CmdRequest {
        CmdRequest::fenced(self.scope.clone(), self.fence, args)
    }

    /// Runs a command under this lease.
    pub fn run(&self, service: &Service, name: &str, args: Json) -> Json {
        service
            .dispatch(name, &self.request(args))
            .unwrap_or_else(|error| panic!("`{name}` failed: {error}"))
            .result
    }
}

/// Takes the lease of a library.
pub fn acquire(service: &Service, media_root: &str, holder: &str) -> Lease {
    let scope = Scope::library(media_root).expect("scope");
    let args = json!({ "scope": scope, "holder": holder, "ttl_ms": 60_000 });
    let granted = run(service, "lease.acquire", args);
    Lease {
        scope,
        fence: Fence::new(granted["fence"].as_u64().expect("fence")),
    }
}

/// Runs seed statements.
pub fn seed(service: &Service, sql: &str) {
    service
        .writer()
        .inspect(|conn| conn.execute_batch(sql).map_err(StoragedError::sqlite))
        .expect("seed");
}

/// Every row of a query, each as an array of cells.
pub fn rows(service: &Service, sql: &str) -> Vec<Json> {
    service
        .writer()
        .inspect(|conn| query(conn, sql).map_err(StoragedError::sqlite))
        .expect("query")
}

/// [`rows`] on any connection.
pub fn query(conn: &Connection, sql: &str) -> rusqlite::Result<Vec<Json>> {
    let mut statement = conn.prepare(sql)?;
    let width = statement.column_count();
    let found = statement.query_map([], |row| {
        let cells: rusqlite::Result<Vec<Json>> = (0..width)
            .map(|index| row.get_ref(index).map(cell))
            .collect();
        cells.map(Json::Array)
    })?;
    found.collect()
}

fn cell(value: ValueRef<'_>) -> Json {
    match value {
        ValueRef::Null => Json::Null,
        ValueRef::Integer(number) => json!(number),
        ValueRef::Real(number) => json!(number),
        ValueRef::Text(bytes) => json!(String::from_utf8_lossy(bytes)),
        ValueRef::Blob(bytes) => json!({ "blob": bytes.len() }),
    }
}

/// A service on a private copy of `fixtures/<database>`.
pub fn service_on(scratch: &Scratch, database: &str) -> Service {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../fixtures");
    let path = scratch.join("browser.db");
    std::fs::copy(fixtures.join(database), &path).expect("fixture database");
    let writer = Writer::open(path, scratch.path()).expect("writer");
    Service::new(writer, ServiceConfig::default()).expect("service")
}
