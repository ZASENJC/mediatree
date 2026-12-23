//! Shared scaffolding. Every test runs on a real database file, because WAL and file
//! replacement cannot be tested in memory.

#![allow(dead_code)]

pub mod process;
pub mod removed;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rusqlite::types::ValueRef;
use rusqlite::Connection;
use serde_json::{json, Value as Json};
use storage_api::{CmdRequest, Fence, Scope};
use storaged::{ErrorCode, Service, ServiceConfig, StoragedError, Writer};

/// A directory that is removed when the test drops it.
#[derive(Debug)]
pub struct Scratch {
    path: PathBuf,
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

impl Scratch {
    /// Creates a fresh scratch directory named after `label`.
    pub fn new(label: &str) -> Self {
        let index = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("storaged-{}-{label}-{index}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("scratch dir");
        Self { path }
    }

    /// The new directory `path`.
    pub fn at(path: PathBuf) -> Self {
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

/// A service on the database in `scratch`, which is created if needed.
pub fn service(scratch: &Scratch) -> Service {
    let open = || Writer::open(scratch.join("browser.db"), scratch.path());
    let started = Instant::now();
    let mut writer = open();
    // A process that another test is starting has a copy of every open lock until its `exec`.
    while matches!(&writer, Err(error) if error.code == ErrorCode::Busy)
        && started.elapsed() < Duration::from_secs(10)
    {
        std::thread::sleep(Duration::from_millis(5));
        writer = open();
    }
    Service::new(writer.expect("writer"), ServiceConfig::default()).expect("service")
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
