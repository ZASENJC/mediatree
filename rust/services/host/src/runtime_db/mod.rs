//! `runtime.db`: the host's own database (modules, generations, events, tasks).
//!
//! It describes the running installation and is never replaced by a restore. The host
//! writes nothing to `browser.db`.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use contracts::events::EventEnvelope;
use rusqlite::{params, Connection, OptionalExtension};

use crate::supervisor::StateChange;

mod events;
mod swaps;
mod tasks;

pub use events::{ConsumerOffset, StoredEvent};
pub use swaps::{BadVersion, SwapOutcome, SwapRecord};

/// The database file name inside the data directory.
pub const RUNTIME_DB_FILE: &str = "runtime.db";

/// What a damaged database is renamed to, for whoever wants to look at it. Its being there
/// also proves that this installation has been in use.
pub const DAMAGED_DB_FILE: &str = "runtime.db.damaged";

/// Set once an administrator has existed; keeps first-run setup closed afterwards.
pub const ADMIN_CONFIGURED: &str = "admin_configured";

/// Which one-time data migrations have run (DIFF-009).
pub const LEDGER_DDL: &str = mt_store::migrate::media_root_cleanup::RUNTIME_LEDGER_DDL;

/// Read `tests/databases.rs` before changing it: earlier versions open the same file.
const RUNTIME_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS modules (
    id          TEXT PRIMARY KEY,
    kind        TEXT NOT NULL,
    version     TEXT NOT NULL,
    state       TEXT NOT NULL,
    generation  INTEGER NOT NULL,
    entry       TEXT NOT NULL,
    hot_swap    TEXT NOT NULL,
    last_error  TEXT,
    updated_at  TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE IF NOT EXISTS generations (
    module      TEXT NOT NULL,
    generation  INTEGER NOT NULL,
    state       TEXT NOT NULL,
    started_at  TEXT NOT NULL DEFAULT (datetime('now')),
    stopped_at  TEXT,
    exit_code   INTEGER,
    PRIMARY KEY (module, generation)
);

CREATE TABLE IF NOT EXISTS host_facts (
    name   TEXT PRIMARY KEY,
    value  TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS events (
    seq      INTEGER PRIMARY KEY AUTOINCREMENT,
    id       TEXT NOT NULL,
    type     TEXT NOT NULL,
    version  INTEGER NOT NULL,
    source   TEXT NOT NULL,
    ts       TEXT NOT NULL,
    key      TEXT NOT NULL,
    data     TEXT NOT NULL,
    UNIQUE (id)
);

CREATE INDEX IF NOT EXISTS events_by_type ON events (type, seq);
CREATE INDEX IF NOT EXISTS events_by_key ON events (key, seq);

CREATE TABLE IF NOT EXISTS consumer_offsets (
    consumer    TEXT NOT NULL,
    type        TEXT NOT NULL,
    seq         INTEGER NOT NULL,
    updated_at  TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (consumer, type)
);

CREATE TABLE IF NOT EXISTS update_records (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    version     TEXT NOT NULL,
    mode        TEXT NOT NULL,
    status      TEXT NOT NULL,
    note        TEXT,
    created_at  TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE IF NOT EXISTS hot_swaps (
    id                INTEGER PRIMARY KEY AUTOINCREMENT,
    module            TEXT NOT NULL,
    from_generation   INTEGER,
    to_generation     INTEGER NOT NULL,
    version           TEXT NOT NULL,
    package_sha256    TEXT NOT NULL,
    outcome           TEXT NOT NULL,
    reason            TEXT,
    created_at        TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE INDEX IF NOT EXISTS hot_swaps_by_module ON hot_swaps (module, id);

CREATE TABLE IF NOT EXISTS bad_versions (
    module     TEXT NOT NULL,
    version    TEXT NOT NULL,
    reason     TEXT NOT NULL,
    marked_at  TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (module, version)
);
"#;

/// Why a `runtime.db` operation failed.
#[derive(Debug)]
pub enum RuntimeDbError {
    /// SQLite rejected a statement or could not open the file.
    Sqlite(rusqlite::Error),
    /// The file is not a database, or its structure is broken.
    Damaged(String),
    /// An event's `data` could not be serialised, so it could not be stored.
    EventPayload(String),
    /// A filesystem step failed (creating the data directory).
    Io {
        /// What was being done.
        detail: String,
    },
}

impl From<rusqlite::Error> for RuntimeDbError {
    fn from(error: rusqlite::Error) -> Self {
        RuntimeDbError::Sqlite(error)
    }
}

impl std::fmt::Display for RuntimeDbError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RuntimeDbError::Sqlite(error) => write!(formatter, "runtime.db: {error}"),
            RuntimeDbError::Damaged(detail) => write!(formatter, "runtime.db: {detail}"),
            RuntimeDbError::EventPayload(detail) => {
                write!(formatter, "runtime.db: event payload: {detail}")
            }
            RuntimeDbError::Io { detail } => write!(formatter, "runtime.db: {detail}"),
        }
    }
}

impl std::error::Error for RuntimeDbError {}

impl RuntimeDbError {
    fn is_damage(&self) -> bool {
        use rusqlite::ErrorCode::{DatabaseCorrupt, NotADatabase};
        match self {
            RuntimeDbError::Damaged(_) => true,
            RuntimeDbError::Sqlite(error) => {
                matches!(
                    error.sqlite_error_code(),
                    Some(DatabaseCorrupt | NotADatabase)
                )
            }
            _ => false,
        }
    }
}

/// Renames the database with its log. The log goes first: beside a new database, it would
/// be taken for that one's.
fn set_aside(data_dir: &Path) -> Result<(), RuntimeDbError> {
    for part in ["-shm", "-wal", ""] {
        let from = data_dir.join(format!("{RUNTIME_DB_FILE}{part}"));
        let to = data_dir.join(format!("{DAMAGED_DB_FILE}{part}"));
        let moved = match std::fs::rename(&from, &to) {
            // One from an earlier time does not belong to this database.
            Err(error) if error.kind() == ErrorKind::NotFound => std::fs::remove_file(&to),
            moved => moved,
        };
        match moved {
            Err(error) if error.kind() != ErrorKind::NotFound => {
                return Err(RuntimeDbError::Io {
                    detail: format!("cannot rename {}: {error}", from.display()),
                })
            }
            _ => {}
        }
    }
    Ok(())
}

/// One row of `modules`: what `/api/modules` reports from disk, minus live probes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleRecord {
    /// Module id.
    pub id: String,
    /// `module.json`'s `kind`, as its wire spelling.
    pub kind: String,
    /// App-package version (ADR-009).
    pub version: String,
    /// Lifecycle state.
    pub state: String,
    /// Generation currently recorded.
    pub generation: u64,
    /// Entry point relative to the module directory.
    pub entry: String,
    /// `hot_swap` spelling (`allowed` / `restart-only`).
    pub hot_swap: String,
    /// Most recent failure, when the last transition was a failure.
    pub last_error: Option<String>,
}

/// One `generations` row: the audit trail of a module's process lifetimes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenerationRecord {
    /// Module id.
    pub module: String,
    /// Generation number.
    pub generation: u64,
    /// `starting` / `ready` / `stopped` / …
    pub state: String,
    /// Formatted start timestamp.
    pub started_at: String,
    /// Formatted stop timestamp, when it ended.
    pub stopped_at: Option<String>,
    /// Exit code, when it exited normally.
    pub exit_code: Option<i32>,
}

/// One `update_records` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateRecord {
    /// Auto-assigned id.
    pub id: i64,
    /// The version the update targeted.
    pub version: String,
    /// `app-package` / `docker-image` / `hot-swap`.
    pub mode: String,
    /// `pending` / `success` / `error`.
    pub status: String,
    /// Optional free text.
    pub note: Option<String>,
    /// Formatted creation timestamp.
    pub created_at: String,
}

/// `data/runtime.db`, owned by the host.
///
/// One connection is enough, because SQLite serialises writers anyway.
#[derive(Debug)]
pub struct RuntimeDb {
    conn: Connection,
    path: PathBuf,
}

impl RuntimeDb {
    /// Opens the database, after replacing one that is damaged by an empty one. It holds
    /// nothing the library depends on. Returns also what was wrong with it.
    ///
    /// # Errors
    ///
    /// As [`RuntimeDb::open`], for anything but damage.
    pub fn open_or_replace(
        data_dir: impl AsRef<Path>,
    ) -> Result<(Self, Option<String>), RuntimeDbError> {
        let data_dir = data_dir.as_ref();
        match Self::open(data_dir).and_then(Self::checked) {
            Err(error) if error.is_damage() => {
                set_aside(data_dir)?;
                Ok((Self::open(data_dir)?, Some(error.to_string())))
            }
            opened => Ok((opened?, None)),
        }
    }

    /// Reads every page, because opening does not notice a damaged one.
    fn checked(self) -> Result<Self, RuntimeDbError> {
        let found: String = self
            .conn
            .query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
        if found == "ok" {
            Ok(self)
        } else {
            Err(RuntimeDbError::Damaged(found))
        }
    }

    /// Opens (creating if needed) `<data_dir>/runtime.db` and applies the schema.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError`] when the directory cannot be created, the file cannot be
    /// opened, or the schema batch fails.
    pub fn open(data_dir: impl AsRef<Path>) -> Result<Self, RuntimeDbError> {
        let data_dir = data_dir.as_ref();
        std::fs::create_dir_all(data_dir).map_err(|error| RuntimeDbError::Io {
            detail: format!("cannot create {}: {error}", data_dir.display()),
        })?;
        let path = data_dir.join(RUNTIME_DB_FILE);
        let conn = Connection::open(&path)?;
        // `busy_timeout` before anything else: a concurrent reader (an operator's
        // `sqlite3`, or the gateway asking for module state) must not turn into an
        // immediate `SQLITE_BUSY`.
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.execute_batch(LEDGER_DDL)?;
        conn.execute_batch(RUNTIME_SCHEMA)?;
        conn.execute_batch(tasks::SCHEMA)?;
        Ok(Self { conn, path })
    }

    /// Opens an in-memory database with the same schema, for tests.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError`] only if the schema batch is wrong, which a test wants to
    /// know about anyway.
    pub fn open_in_memory() -> Result<Self, RuntimeDbError> {
        let conn = Connection::open_in_memory()?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.execute_batch(LEDGER_DDL)?;
        conn.execute_batch(RUNTIME_SCHEMA)?;
        conn.execute_batch(tasks::SCHEMA)?;
        Ok(Self {
            conn,
            path: PathBuf::from(":memory:"),
        })
    }

    /// The file this handle is bound to (`:memory:` in tests).
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The connection, for the ledger of one-time data migrations.
    #[must_use]
    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    // ---- modules ---------------------------------------------------------

    /// Inserts or replaces a module's registry row.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn upsert_module(&self, record: &ModuleRecord) -> Result<(), RuntimeDbError> {
        self.conn.execute(
            "INSERT INTO modules (id, kind, version, state, generation, entry, hot_swap, last_error, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, datetime('now'))
             ON CONFLICT(id) DO UPDATE SET
                 kind = excluded.kind,
                 version = excluded.version,
                 state = excluded.state,
                 generation = excluded.generation,
                 entry = excluded.entry,
                 hot_swap = excluded.hot_swap,
                 last_error = excluded.last_error,
                 updated_at = excluded.updated_at",
            params![
                record.id,
                record.kind,
                record.version,
                record.state,
                generation_param(record.generation),
                record.entry,
                record.hot_swap,
                record.last_error,
            ],
        )?;
        Ok(())
    }

    /// Stores a module's new state and its event, both or neither.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError`] on a rejected statement.
    pub fn record_transition(
        &self,
        change: &StateChange,
        event: &EventEnvelope,
    ) -> Result<i64, RuntimeDbError> {
        let transaction = self.conn.unchecked_transaction()?;
        self.conn.execute(
            "UPDATE modules SET state = ?2, generation = ?3, last_error = ?4, updated_at = datetime('now')
             WHERE id = ?1",
            params![
                change.module,
                change.to.as_str(),
                generation_param(change.generation),
                change.error,
            ],
        )?;
        let seq = self.publish_event(event)?;
        transaction.commit()?;
        Ok(seq)
    }

    /// Upserts the `generations` row when a process starts.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn record_generation_started(
        &self,
        module: &str,
        generation: u64,
        state: &str,
    ) -> Result<(), RuntimeDbError> {
        self.conn.execute(
            "INSERT INTO generations (module, generation, state, started_at)
             VALUES (?1, ?2, ?3, datetime('now'))
             ON CONFLICT(module, generation) DO UPDATE SET
                 state = excluded.state,
                 started_at = excluded.started_at,
                 stopped_at = NULL,
                 exit_code = NULL",
            params![module, generation_param(generation), state],
        )?;
        Ok(())
    }

    /// Closes a `generations` row.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn record_generation_stopped(
        &self,
        module: &str,
        generation: u64,
        state: &str,
        exit_code: Option<i32>,
    ) -> Result<(), RuntimeDbError> {
        self.conn.execute(
            "UPDATE generations SET state = ?3, stopped_at = datetime('now'), exit_code = ?4
             WHERE module = ?1 AND generation = ?2",
            params![module, generation_param(generation), state, exit_code],
        )?;
        Ok(())
    }

    /// Every registered module, ordered by id (so `/api/modules` is stable).
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn modules(&self) -> Result<Vec<ModuleRecord>, RuntimeDbError> {
        let mut statement = self.conn.prepare(
            "SELECT id, kind, version, state, generation, entry, hot_swap, last_error
             FROM modules ORDER BY id",
        )?;
        let rows = statement.query_map([], read_module)?;
        let mut records = Vec::new();
        for row in rows {
            records.push(row?);
        }
        Ok(records)
    }

    /// One module's row.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn module(&self, id: &str) -> Result<Option<ModuleRecord>, RuntimeDbError> {
        let record = self
            .conn
            .query_row(
                "SELECT id, kind, version, state, generation, entry, hot_swap, last_error
                 FROM modules WHERE id = ?1",
                params![id],
                read_module,
            )
            .optional()?;
        Ok(record)
    }

    /// The `generations` history of one module, newest first.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn generations(&self, module: &str) -> Result<Vec<GenerationRecord>, RuntimeDbError> {
        let mut statement = self.conn.prepare(
            "SELECT module, generation, state, started_at, stopped_at, exit_code
             FROM generations WHERE module = ?1 ORDER BY generation DESC",
        )?;
        let rows = statement.query_map(params![module], |row| {
            Ok(GenerationRecord {
                module: row.get(0)?,
                generation: u64::try_from(row.get::<_, i64>(1)?.max(0)).unwrap_or(u64::MAX),
                state: row.get(2)?,
                started_at: row.get(3)?,
                stopped_at: row.get(4)?,
                exit_code: row.get(5)?,
            })
        })?;
        let mut records = Vec::new();
        for row in rows {
            records.push(row?);
        }
        Ok(records)
    }

    /// The highest generation ever recorded for `module`, so a restart continues
    /// counting instead of reusing a number.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn highest_generation(&self, module: &str) -> Result<Option<u64>, RuntimeDbError> {
        let highest: Option<i64> = self
            .conn
            .query_row(
                "SELECT MAX(generation) FROM generations WHERE module = ?1",
                params![module],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        Ok(highest.map(|value| u64::try_from(value.max(0)).unwrap_or(u64::MAX)))
    }

    /// A remembered value, such as [`ADMIN_CONFIGURED`].
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn fact(&self, name: &str) -> Result<Option<String>, RuntimeDbError> {
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM host_facts WHERE name = ?1",
                params![name],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Remembers a value across restarts.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn set_fact(&self, name: &str, value: &str) -> Result<(), RuntimeDbError> {
        self.conn.execute(
            "INSERT INTO host_facts (name, value) VALUES (?1, ?2)
             ON CONFLICT(name) DO UPDATE SET value = excluded.value",
            params![name, value],
        )?;
        Ok(())
    }

    // ---- update records --------------------------------------------------

    /// Appends an update record.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn record_update(
        &self,
        version: &str,
        mode: &str,
        status: &str,
        note: Option<&str>,
    ) -> Result<i64, RuntimeDbError> {
        self.conn.execute(
            "INSERT INTO update_records (version, mode, status, note)
             VALUES (?1, ?2, ?3, ?4)",
            params![version, mode, status, note],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// All update records, newest first.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn update_records(&self) -> Result<Vec<UpdateRecord>, RuntimeDbError> {
        let mut statement = self.conn.prepare(
            "SELECT id, version, mode, status, note, created_at
             FROM update_records ORDER BY id DESC",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(UpdateRecord {
                id: row.get(0)?,
                version: row.get(1)?,
                mode: row.get(2)?,
                status: row.get(3)?,
                note: row.get(4)?,
                created_at: row.get(5)?,
            })
        })?;
        let mut records = Vec::new();
        for row in rows {
            records.push(row?);
        }
        Ok(records)
    }
}

/// `u64` → SQLite's signed integer. A generation above `i64::MAX` is not a real
/// value; clamping keeps the store total instead of panicking on a debug assertion.
fn generation_param(generation: u64) -> i64 {
    i64::try_from(generation).unwrap_or(i64::MAX)
}

/// Reads one `modules` row.
fn read_module(row: &rusqlite::Row<'_>) -> rusqlite::Result<ModuleRecord> {
    Ok(ModuleRecord {
        id: row.get(0)?,
        kind: row.get(1)?,
        version: row.get(2)?,
        state: row.get(3)?,
        generation: u64::try_from(row.get::<_, i64>(4)?.max(0)).unwrap_or(u64::MAX),
        entry: row.get(5)?,
        hot_swap: row.get(6)?,
        last_error: row.get(7)?,
    })
}

#[cfg(test)]
mod tests;
