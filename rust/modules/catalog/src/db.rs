//! The module's read-only database handle.
//!
//! # Why a `Mutex<ReadOnlyStore>` here and not a pool
//!
//! ADR-006 gives every module a **read-only** connection opened through
//! `mt_store::open_readonly`, which installs the authorizer, `query_only = 1` and
//! `busy_timeout = 5000`. A connection is `Send` but not `Sync`, so sharing it
//! across handler tasks needs interior mutability. Both obvious alternatives are
//! wrong for this workload:
//!
//! * a pool multiplies read-only connections without adding throughput a
//!   single-user media server can use;
//! * an `RwLock` suggests concurrent readers, but the connection's own `&mut self`
//!   methods serialise anyway, so it would be a `Mutex` with a nicer name.
//!
//! `Mutex<ReadOnlyStore>` is therefore both honest and sufficient. It lives in the
//! module struct (behind the `Arc` the SDK owns), never in a `static` — 06 red line
//! 4 forbids the latter and `cargo xtask check-globals` scans for it.
//!
//! # Why the closure receives the store, not the connection type
//!
//! This crate must not name the storage crate's connection type (red line 3:
//! `cargo xtask check-sql` rejects the marker `rusqlite::` outside the storage
//! layer). The closure therefore receives the [`ReadOnlyStore`] and asks it for
//! `connection()`, whose type is inferred — so the module can call
//! `mt_store::queries::*` without an `extern crate` of its own.
//!
//! # Failure mode
//!
//! A missing database file is not a panic: [`CatalogDb::open_or_none`] returns
//! `None`, the module reports `Readiness::Starting`, and every route answers
//! `500 Internal Server Error` — the same answer the Python backend gives when
//! `browser.db` cannot be opened (an unhandled exception in the handler).

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use mt_store::pyjson::Value;
use mt_store::queries::QueryError;
use mt_store::readonly::{open_readonly, OpenError, ReadGrant, ReadOnlyStore};

/// Tables this module reads, i.e. its `storage.read` grant in E1b's manifest.
///
/// Kept as one list so the grant, the status file and the eventual `module.json`
/// cannot disagree. `javdb_cache` is here because `get_movie_detail` backfills
/// from it (DIFF-027); `user_data`/`tags` because every list response carries
/// `tags` and `progress_percent`.
pub const READ_TABLES: [&str; 8] = [
    "movies",
    "tags",
    "user_data",
    "categories",
    "library_settings",
    "library_passwords",
    "folder_special_settings",
    "javdb_cache",
];

/// The grant derived from [`READ_TABLES`].
#[must_use]
pub fn read_grant() -> ReadGrant {
    ReadGrant::all_tables(READ_TABLES)
}

/// Why the read-only handle could not be installed.
#[derive(Debug)]
pub enum DbError {
    /// `open_readonly` refused (missing file, unreadable, ...).
    Open(OpenError),
}

impl std::fmt::Display for DbError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DbError::Open(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for DbError {}

/// The module's read-only database.
#[derive(Debug)]
pub struct CatalogDb {
    store: Mutex<ReadOnlyStore>,
    path: PathBuf,
}

impl CatalogDb {
    /// Opens `path` read-only with the catalog grant.
    ///
    /// # Errors
    ///
    /// [`DbError::Open`] when the file is missing or unreadable.
    pub fn open(path: &Path) -> Result<Self, DbError> {
        let store = open_readonly(path, read_grant()).map_err(DbError::Open)?;
        Ok(Self {
            store: Mutex::new(store),
            path: path.to_path_buf(),
        })
    }

    /// Opens `path`, or reports `None` when it cannot be opened.
    ///
    /// The caller decides between "degrade" and "fail": a mounted module should
    /// answer 500s rather than exit, so this is the constructor it uses.
    #[must_use]
    pub fn open_or_none(path: Option<&Path>) -> Option<Self> {
        let path = path?;
        Self::open(path).ok()
    }

    /// The file this handle reads.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Runs `read` with the guarded store.
    ///
    /// A poisoned lock is recovered (`into_inner`) instead of panicking: a
    /// poisoned handle means one request panicked while holding the mutex, and
    /// refusing every later read would turn a single bug into a dead module.
    pub fn with<R>(&self, read: impl FnOnce(&ReadOnlyStore) -> R) -> R {
        let guard = match self.store.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        read(&guard)
    }
}

/// The one place a query failure becomes an HTTP answer.
///
/// Every handler returns `Result<Value, QueryError>` and this converts it;
/// keeping that in one function is what makes "no route leaks a diagnostic"
/// checkable by reading four lines instead of thirteen handlers.
///
/// # Errors
///
/// [`crate::failure::Failure::Internal`] for any storage error, after logging it.
pub fn query_or_500(result: Result<Value, QueryError>) -> Result<Value, crate::failure::Failure> {
    result.map_err(|error| {
        // The log keeps the diagnostic; the response is the frozen
        // `500 {"detail": "Internal Server Error"}` (03 §1.1 forbids a stack).
        tracing::error!(error = %error, "catalog read query failed");
        crate::failure::Failure::internal()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grant_covers_every_table_the_read_path_touches() {
        let grant = read_grant();
        for table in READ_TABLES {
            assert!(grant.mentions_table(table), "grant is missing {table}");
        }
        assert_eq!(READ_TABLES.len(), 8);
    }

    #[test]
    fn missing_path_is_reported_not_panicked() {
        assert!(CatalogDb::open_or_none(None).is_none());
        assert!(CatalogDb::open_or_none(Some(Path::new("/definitely/not/here.db"))).is_none());
    }
}
