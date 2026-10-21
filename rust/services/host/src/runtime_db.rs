//! `data/runtime.db` — the host's own database (`02-architecture.md` §5, task card C4d).
//!
//! # What lives here, and why not in `browser.db`
//!
//! `02 §5`: `runtime.db` is written by `mt-host` and holds "模块注册、代次、任务、
//! 检查点、事件及消费偏移、更新记录". `05-data-compat.md` §1 forbids new tables,
//! columns and indexes in `browser.db`, and the two files have different lifetimes:
//! a restore replaces `browser.db` from a backup, while `runtime.db` describes the
//! *current run* and must survive that restore untouched.
//!
//! # The schema
//!
//! | table | contents |
//! |---|---|
//! | `data_migrations` | D1's DIFF-009 ledger (the DDL is `mt-store`'s, not respelled) |
//! | `modules` | registration + current state + generation + last error |
//! | `generations` | one row per process lifetime: started / stopped / exit code |
//! | `events` | the append-only event log of `03 §5` |
//! | `consumer_offsets` | `(consumer, type) → seq`, at-least-once delivery |
//! | `update_records` | 更新记录 (`02 §5`) |
//! | `hot_swaps` | every activation attempt, with its outcome and reason (C8) |
//! | `bad_versions` | versions `04 §2` row 3 marked after a post-swap crashloop (C8) |
//!
//! # At-least-once delivery and offsets (`03 §5`)
//!
//! `03 §5` requires the event log to be durable, delivery to be at least once, and
//! consumers to record `(consumer, type)` offsets. That is what
//! [`RuntimeDb::publish_event`] + [`RuntimeDb::events_since`] +
//! [`RuntimeDb::ack_event`] do: `events.seq` is a monotone `AUTOINCREMENT` primary
//! key, so a consumer that stores the last `seq` it handled resumes after a restart,
//! and a redelivery is a re-read of the same row — which is why `02 §3.2` requires
//! every handler to be idempotent.
//!
//! # Why SQL is allowed here
//!
//! Red line 3 (`06-collaboration.md` §3): `rusqlite` and SQL literals may appear in
//! `services/storaged`, `crates/mt-store` and **`services/host` (runtime.db only)**.
//! `cargo xtask check-sql` grants exactly that, and this file is the only place in
//! the crate that uses it. `browser.db` is never opened here.
//!
//! # WAL and durability
//!
//! `journal_mode=WAL` and `synchronous=FULL`: the host records a transition before
//! it acts on it, and a torn write would leave a module recorded as `ready` while
//! its process was never started. `FULL` costs one fsync per transaction, and the
//! host takes a handful per minute.

use std::path::{Path, PathBuf};

use contracts::events::{EventEnvelope, EventType};
use rusqlite::{params, Connection, OptionalExtension};

/// The database file name inside the data directory (`02 §5`).
pub const RUNTIME_DB_FILE: &str = "runtime.db";

/// D1's ledger DDL, reused rather than respelled so DIFF-009's marker has exactly
/// one home (`mt_store::migrate::media_root_cleanup::RUNTIME_LEDGER_DDL`).
pub const LEDGER_DDL: &str = mt_store::migrate::media_root_cleanup::RUNTIME_LEDGER_DDL;

/// The schema of everything C4 owns. Every statement is `IF NOT EXISTS`, so opening
/// a database written by an older build is a no-op.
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
            RuntimeDbError::EventPayload(detail) => {
                write!(formatter, "runtime.db: event payload: {detail}")
            }
            RuntimeDbError::Io { detail } => write!(formatter, "runtime.db: {detail}"),
        }
    }
}

impl std::error::Error for RuntimeDbError {}

/// One row of `modules`: what `/api/modules` reports from disk, minus live probes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleRecord {
    /// Module id.
    pub id: String,
    /// `module.json`'s `kind`, as its wire spelling.
    pub kind: String,
    /// App-package version (ADR-009).
    pub version: String,
    /// Lifecycle state spelling (`03 §7`).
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

/// One `events` row, as stored.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredEvent {
    /// Monotone sequence number; the offset a consumer acknowledges.
    pub seq: i64,
    /// The envelope as published.
    pub envelope: EventEnvelope,
}

/// A consumer's progress through one event type (`03 §5`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsumerOffset {
    /// Consumer id (`<module>@<gen>`).
    pub consumer: String,
    /// Event type.
    pub kind: String,
    /// The highest acknowledged `seq`.
    pub seq: i64,
}

/// One `update_records` row (`02 §5`: 更新记录 lives in runtime.db).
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

/// How a hot-swap attempt ended, as `hot_swaps.outcome` spells it.
///
/// `04 §2` gives three refusals and one success, and the difference between them is what
/// an operator has to act on, so each gets its own spelling rather than a boolean.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwapOutcome {
    /// All eight steps completed: the new generation serves and the old one drained.
    Activated,
    /// Step 2 refused the package; the staging directory was deleted.
    Refused,
    /// Step 3 or 4 failed; the new process was ended and the route table never moved.
    LaunchFailed,
    /// Step 5 completed but the new generation crashed inside the 60 s window, so the
    /// previous one was put back (`04 §2` row 3).
    RolledBack,
}

impl SwapOutcome {
    /// The `hot_swaps.outcome` spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            SwapOutcome::Activated => "activated",
            SwapOutcome::Refused => "refused",
            SwapOutcome::LaunchFailed => "launch_failed",
            SwapOutcome::RolledBack => "rolled_back",
        }
    }

    /// Parse the spelling back.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "activated" => Some(SwapOutcome::Activated),
            "refused" => Some(SwapOutcome::Refused),
            "launch_failed" => Some(SwapOutcome::LaunchFailed),
            "rolled_back" => Some(SwapOutcome::RolledBack),
            _ => None,
        }
    }
}

/// One `hot_swaps` row: an activation attempt and how it ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwapRecord {
    /// Auto-assigned id, monotone in attempt order.
    pub id: i64,
    /// Module id.
    pub module: String,
    /// The generation being replaced, when there was one.
    pub from_generation: Option<u64>,
    /// The generation the attempt would have installed (or did install).
    pub to_generation: u64,
    /// The package's `version` (ADR-009: the app-package version).
    pub version: String,
    /// The staging directory's hash (`02 §5`'s `<sha>`).
    pub package_sha256: String,
    /// How it ended.
    pub outcome: SwapOutcome,
    /// The Chinese reason, for every outcome except `activated`.
    pub reason: Option<String>,
    /// Formatted creation timestamp.
    pub created_at: String,
}

/// One `bad_versions` row: a version `04 §2` row 3 says not to try again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadVersion {
    /// Module id.
    pub module: String,
    /// The version that crashlooped after a swap.
    pub version: String,
    /// Why it was marked.
    pub reason: String,
    /// When.
    pub marked_at: String,
}

/// `data/runtime.db`, owned by the host.
///
/// One connection: SQLite serialises writers anyway, and a second connection would
/// only add lock contention. The handle lives in the host's state (an `Arc` field),
/// never in a process global (06 red line 4).
#[derive(Debug)]
pub struct RuntimeDb {
    conn: Connection,
    path: PathBuf,
}

impl RuntimeDb {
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

    /// The raw connection, for D1's DIFF-009 ledger (its trait needs one).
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

    /// Records a state change only (the common case: the manifest did not move).
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn record_state(
        &self,
        module: &str,
        state: &str,
        generation: u64,
        last_error: Option<&str>,
    ) -> Result<(), RuntimeDbError> {
        self.conn.execute(
            "UPDATE modules SET state = ?2, generation = ?3, last_error = ?4, updated_at = datetime('now')
             WHERE id = ?1",
            params![module, state, generation_param(generation), last_error],
        )?;
        Ok(())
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
    /// counting instead of reusing a number (03 §3.1: 代次单调递增).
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

    // ---- events ----------------------------------------------------------

    /// Appends an event, returning its `seq`.
    ///
    /// A retried publish is a no-op **and does not consume a sequence number**:
    /// SQLite's `AUTOINCREMENT` reserves a rowid before the constraint check, so an
    /// `INSERT OR IGNORE` that lost that check would leave a permanent gap in `seq`.
    /// Checking first keeps the log dense, which is what lets "offset == `MAX(seq)`"
    /// mean "caught up".
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::EventPayload`] when `data` cannot be serialised, or
    /// [`RuntimeDbError::Sqlite`].
    pub fn publish_event(&self, envelope: &EventEnvelope) -> Result<i64, RuntimeDbError> {
        if let Some(existing) = self
            .conn
            .query_row(
                "SELECT seq FROM events WHERE id = ?1",
                params![envelope.id],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
        {
            return Ok(existing);
        }
        let data = serde_json::Value::Object(envelope.data.clone());
        let payload = serde_json::to_string(&data)
            .map_err(|error| RuntimeDbError::EventPayload(error.to_string()))?;
        self.conn.execute(
            "INSERT INTO events (id, type, version, source, ts, key, data)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                envelope.id,
                envelope.kind.as_str(),
                envelope.version,
                envelope.source,
                envelope.ts,
                envelope.key,
                payload,
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Events after `after_seq`, optionally restricted to `types`.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError`] on a rejected statement or an uninterpretable row.
    pub fn events_since(
        &self,
        after_seq: i64,
        types: &[EventType],
        limit: usize,
    ) -> Result<Vec<StoredEvent>, RuntimeDbError> {
        let limit = i64::try_from(limit.max(1)).unwrap_or(i64::MAX);
        let mut records: Vec<StoredEvent> = Vec::new();
        if types.is_empty() {
            let mut statement = self.conn.prepare(
                "SELECT seq, id, type, version, source, ts, key, data
                 FROM events WHERE seq > ?1 ORDER BY seq LIMIT ?2",
            )?;
            let rows = statement.query_map(params![after_seq, limit], read_event)?;
            for row in rows {
                records.push(row?);
            }
            return Ok(records);
        }
        // A `type IN (…)` list built with placeholders, never by string
        // concatenation: an event type is a closed enum, but the SQL is written as
        // if it were not.
        let placeholders: Vec<String> = (0..types.len())
            .map(|index| format!("?{}", index + 3))
            .collect();
        let sql = format!(
            "SELECT seq, id, type, version, source, ts, key, data
             FROM events WHERE seq > ?1 AND type IN ({}) ORDER BY seq LIMIT ?2",
            placeholders.join(", ")
        );
        let mut statement = self.conn.prepare(&sql)?;
        let mut values: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(after_seq), Box::new(limit)];
        for kind in types {
            values.push(Box::new(kind.as_str().to_string()));
        }
        let borrowed: Vec<&dyn rusqlite::ToSql> = values.iter().map(AsRef::as_ref).collect();
        let rows = statement.query_map(borrowed.as_slice(), read_event)?;
        for row in rows {
            records.push(row?);
        }
        Ok(records)
    }

    /// The newest `seq`, i.e. how far a fresh consumer may read.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn latest_seq(&self) -> Result<i64, RuntimeDbError> {
        let seq: i64 =
            self.conn
                .query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |row| {
                    row.get(0)
                })?;
        Ok(seq)
    }

    /// Records that `consumer` has handled every event up to `seq` of `kind`.
    ///
    /// Offsets only move forward: a stale acknowledge from a slow handler must not
    /// rewind another handler's progress.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn ack_event(
        &self,
        consumer: &str,
        kind: EventType,
        seq: i64,
    ) -> Result<(), RuntimeDbError> {
        self.conn.execute(
            "INSERT INTO consumer_offsets (consumer, type, seq, updated_at)
             VALUES (?1, ?2, ?3, datetime('now'))
             ON CONFLICT(consumer, type) DO UPDATE SET
                 seq = MAX(consumer_offsets.seq, excluded.seq),
                 updated_at = excluded.updated_at",
            params![consumer, kind.as_str(), seq],
        )?;
        Ok(())
    }

    /// A consumer's stored offset for `kind`, or `0` when it has none.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn offset(&self, consumer: &str, kind: EventType) -> Result<i64, RuntimeDbError> {
        let seq: Option<i64> = self
            .conn
            .query_row(
                "SELECT seq FROM consumer_offsets WHERE consumer = ?1 AND type = ?2",
                params![consumer, kind.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(seq.unwrap_or(0))
    }

    /// Every stored offset, sorted (diagnostics and the module detail view).
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn offsets(&self) -> Result<Vec<ConsumerOffset>, RuntimeDbError> {
        let mut statement = self
            .conn
            .prepare("SELECT consumer, type, seq FROM consumer_offsets ORDER BY consumer, type")?;
        let rows = statement.query_map([], |row| {
            Ok(ConsumerOffset {
                consumer: row.get(0)?,
                kind: row.get(1)?,
                seq: row.get(2)?,
            })
        })?;
        let mut offsets = Vec::new();
        for row in rows {
            offsets.push(row?);
        }
        Ok(offsets)
    }

    // ---- update records --------------------------------------------------

    /// Appends an update record (`02 §5`: 更新记录).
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

    // ---- hot swap (C8) ---------------------------------------------------

    /// Appends one activation attempt.
    ///
    /// Every attempt is recorded, including the refusals: `04 §2` requires the update
    /// status to show *why* a package was refused, and the row is what survives the
    /// restart that a user's next attempt will involve.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    #[allow(clippy::too_many_arguments)]
    pub fn record_swap(
        &self,
        module: &str,
        from_generation: Option<u64>,
        to_generation: u64,
        version: &str,
        package_sha256: &str,
        outcome: SwapOutcome,
        reason: Option<&str>,
    ) -> Result<i64, RuntimeDbError> {
        self.conn.execute(
            "INSERT INTO hot_swaps
                 (module, from_generation, to_generation, version, package_sha256, outcome, reason)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                module,
                from_generation.map(generation_param),
                generation_param(to_generation),
                version,
                package_sha256,
                outcome.as_str(),
                reason,
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Every activation attempt, newest first.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement or an unknown `outcome`
    /// spelling — the latter is an error rather than a skipped row, because a row this
    /// build cannot read is a version skew a reader has to see.
    pub fn swaps(&self) -> Result<Vec<SwapRecord>, RuntimeDbError> {
        let mut statement = self.conn.prepare(
            "SELECT id, module, from_generation, to_generation, version, package_sha256,
                    outcome, reason, created_at
             FROM hot_swaps ORDER BY id DESC",
        )?;
        let rows = statement.query_map([], |row| {
            let outcome: String = row.get(6)?;
            let Some(outcome) = SwapOutcome::parse(&outcome) else {
                return Err(rusqlite::Error::FromSqlConversionFailure(
                    6,
                    rusqlite::types::Type::Text,
                    Box::new(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("unknown swap outcome `{outcome}`"),
                    )),
                ));
            };
            Ok(SwapRecord {
                id: row.get(0)?,
                module: row.get(1)?,
                from_generation: row
                    .get::<_, Option<i64>>(2)?
                    .map(|value| u64::try_from(value.max(0)).unwrap_or(u64::MAX)),
                to_generation: u64::try_from(row.get::<_, i64>(3)?.max(0)).unwrap_or(u64::MAX),
                version: row.get(4)?,
                package_sha256: row.get(5)?,
                outcome,
                reason: row.get(7)?,
                created_at: row.get(8)?,
            })
        })?;
        let mut records = Vec::new();
        for row in rows {
            records.push(row?);
        }
        Ok(records)
    }

    /// The last attempt for `module`, if any.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn last_swap(&self, module: &str) -> Result<Option<SwapRecord>, RuntimeDbError> {
        Ok(self
            .swaps()?
            .into_iter()
            .find(|record| record.module == module))
    }

    /// Marks `(module, version)` as bad (`04 §2` row 3: "把新版本标记为"坏版本"，之后不再
    /// 自动尝试").
    ///
    /// Idempotent: a second mark keeps the first reason, because the first crash is the
    /// informative one.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn mark_bad_version(
        &self,
        module: &str,
        version: &str,
        reason: &str,
    ) -> Result<(), RuntimeDbError> {
        self.conn.execute(
            "INSERT INTO bad_versions (module, version, reason)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(module, version) DO NOTHING",
            params![module, version, reason],
        )?;
        Ok(())
    }

    /// Every bad version, sorted by module then version.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn bad_versions(&self) -> Result<Vec<BadVersion>, RuntimeDbError> {
        let mut statement = self.conn.prepare(
            "SELECT module, version, reason, marked_at FROM bad_versions ORDER BY module, version",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(BadVersion {
                module: row.get(0)?,
                version: row.get(1)?,
                reason: row.get(2)?,
                marked_at: row.get(3)?,
            })
        })?;
        let mut records = Vec::new();
        for row in rows {
            records.push(row?);
        }
        Ok(records)
    }

    /// Whether `(module, version)` is marked bad.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn is_bad_version(&self, module: &str, version: &str) -> Result<bool, RuntimeDbError> {
        let found: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM bad_versions WHERE module = ?1 AND version = ?2",
                params![module, version],
                |row| row.get(0),
            )
            .optional()?;
        Ok(found.is_some())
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

/// Reads one event row.
///
/// An unknown `type` or a non-object `data` is an error, never a skipped row:
/// silently dropping an event is how at-least-once delivery quietly becomes
/// at-most-once.
fn read_event(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredEvent> {
    let kind: String = row.get(2)?;
    let Some(event_type) = EventType::parse(&kind) else {
        return Err(rusqlite::Error::FromSqlConversionFailure(
            2,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("unknown event type `{kind}`"),
            )),
        ));
    };
    let data: String = row.get(7)?;
    let parsed: serde_json::Value = serde_json::from_str(&data).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            7,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("event data is not JSON: {error}"),
            )),
        )
    })?;
    let serde_json::Value::Object(payload) = parsed else {
        return Err(rusqlite::Error::FromSqlConversionFailure(
            7,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "event data is not a JSON object".to_string(),
            )),
        ));
    };
    Ok(StoredEvent {
        seq: row.get(0)?,
        envelope: EventEnvelope::new(
            // Columns are `seq, id, type, version, source, ts, key, data`, so the
            // envelope's fields are 1 / (type) / 4 / 5 / 6 — `version` at index 3
            // belongs to the envelope's own constant, not to a column read.
            row.get::<_, String>(1)?,
            event_type,
            row.get::<_, String>(4)?,
            row.get::<_, String>(5)?,
            row.get::<_, String>(6)?,
            payload,
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::events::ModuleStateChangedData;

    fn db() -> RuntimeDb {
        RuntimeDb::open_in_memory().expect("in-memory runtime.db")
    }

    fn module_record(id: &str, state: &str, generation: u64) -> ModuleRecord {
        ModuleRecord {
            id: id.to_string(),
            kind: "native-module".to_string(),
            version: "1.2.00".to_string(),
            state: state.to_string(),
            generation,
            entry: format!("bin/mod-{id}"),
            hot_swap: "allowed".to_string(),
            last_error: None,
        }
    }

    /// A distinct ULID per event. `UNIQUE (id)` makes a repeated id a no-op, which
    /// one test asserts on purpose, so every other test needs its own id.
    fn next_ulid() -> String {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(1);
        format!("01J{:022}", COUNTER.fetch_add(1, Ordering::Relaxed))
    }

    fn state_event(module: &str, from: &str, to: &str, generation: u64) -> EventEnvelope {
        let data = ModuleStateChangedData {
            module: module.to_string(),
            from: from.to_string(),
            to: to.to_string(),
            generation,
            error: None,
        };
        EventEnvelope::new(
            next_ulid(),
            EventType::ModuleStateChanged,
            format!("{module}@{generation}"),
            "2026-10-21T08:00:00Z".to_string(),
            format!("module:{module}"),
            serde_json::to_value(&data)
                .expect("payload")
                .as_object()
                .expect("object")
                .clone(),
        )
    }

    /// The schema is created on an empty directory and is idempotent, and the
    /// DIFF-009 ledger shares the same file without a second DDL.
    #[test]
    fn the_schema_is_created_and_reapplied_without_error() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let opened = RuntimeDb::open(dir.path()).expect("open");
        assert_eq!(opened.path(), dir.path().join(RUNTIME_DB_FILE));
        drop(opened);
        let reopened = RuntimeDb::open(dir.path()).expect("reopen");
        assert!(reopened.modules().expect("modules").is_empty());

        let ledger = mt_store::migrate::media_root_cleanup::RuntimeDb::open(reopened.connection())
            .expect("ledger");
        use mt_store::migrate::media_root_cleanup::{MigrationLedger, MEDIA_ROOT_EMPTY_CLEANUP};
        assert!(!ledger.is_applied(MEDIA_ROOT_EMPTY_CLEANUP).expect("read"));
        ledger.mark_applied(MEDIA_ROOT_EMPTY_CLEANUP).expect("mark");
        assert!(ledger.is_applied(MEDIA_ROOT_EMPTY_CLEANUP).expect("read"));
    }

    /// Module rows round-trip and are ordered by id.
    #[test]
    fn modules_round_trip_in_id_order() {
        let db = db();
        db.upsert_module(&module_record("catalog", "starting", 1))
            .expect("insert");
        db.upsert_module(&module_record("artwork", "ready", 2))
            .expect("insert");
        let modules = db.modules().expect("list");
        assert_eq!(
            modules.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            ["artwork", "catalog"]
        );
        assert_eq!(modules[0].generation, 2);

        db.upsert_module(&module_record("catalog", "ready", 3))
            .expect("upsert");
        let catalog = db.module("catalog").expect("get").expect("present");
        assert_eq!(catalog.state, "ready");
        assert_eq!(catalog.generation, 3);
        assert_eq!(db.modules().expect("list").len(), 2);

        db.record_state("catalog", "degraded", 3, Some("probe failed 3x"))
            .expect("record");
        let catalog = db.module("catalog").expect("get").expect("present");
        assert_eq!(catalog.state, "degraded");
        assert_eq!(catalog.last_error.as_deref(), Some("probe failed 3x"));
        assert_eq!(catalog.entry, "bin/mod-catalog");
    }

    /// Generations are monotone across restarts, which is what 03 §3.1 needs.
    #[test]
    fn generations_are_monotone_and_recorded() {
        let db = db();
        assert_eq!(db.highest_generation("catalog").expect("query"), None);
        for generation in 1..=3 {
            db.record_generation_started("catalog", generation, "starting")
                .expect("start");
        }
        db.record_generation_stopped("catalog", 2, "stopped", Some(0))
            .expect("stop");
        assert_eq!(db.highest_generation("catalog").expect("query"), Some(3));

        let history = db.generations("catalog").expect("history");
        assert_eq!(history.len(), 3);
        assert_eq!(history[0].generation, 3, "newest first");
        let stopped = history
            .iter()
            .find(|record| record.generation == 2)
            .expect("generation 2");
        assert_eq!(stopped.state, "stopped");
        assert_eq!(stopped.exit_code, Some(0));
        assert!(stopped.stopped_at.is_some());
        assert!(history[0].stopped_at.is_none(), "generation 3 still runs");
    }

    /// At-least-once delivery: `seq` is dense and monotone, and a retried publish
    /// neither duplicates the row nor burns a sequence number.
    #[test]
    fn publishing_is_ordered_and_idempotent() {
        let db = db();
        let first = state_event("catalog", "stopped", "starting", 1);
        let seq_first = db.publish_event(&first).expect("publish");
        assert_eq!(seq_first, 1);
        assert_eq!(db.latest_seq().expect("latest"), 1);

        assert_eq!(db.publish_event(&first).expect("republish"), seq_first);
        assert_eq!(db.latest_seq().expect("latest"), 1);

        let second = state_event("catalog", "starting", "ready", 1);
        // The retry must not have consumed seq 2.
        assert_eq!(db.publish_event(&second).expect("publish"), 2);
        assert_eq!(db.latest_seq().expect("latest"), 2);
    }

    /// A consumer resumes from its stored offset, and offsets never rewind.
    #[test]
    fn offsets_are_durable_and_monotone() {
        let db = db();
        for (index, state) in ["starting", "ready", "degraded"].iter().enumerate() {
            let event = state_event("catalog", "ready", state, index as u64 + 1);
            db.publish_event(&event).expect("publish");
        }
        assert_eq!(
            db.offset("gateway@1", EventType::ModuleStateChanged)
                .expect("offset"),
            0
        );

        let batch = db
            .events_since(0, &[EventType::ModuleStateChanged], 10)
            .expect("read");
        assert_eq!(batch.len(), 3);
        assert_eq!(batch[0].seq, 1);

        db.ack_event("gateway@1", EventType::ModuleStateChanged, batch[1].seq)
            .expect("ack");
        assert_eq!(
            db.offset("gateway@1", EventType::ModuleStateChanged)
                .expect("offset"),
            2
        );

        db.ack_event("gateway@1", EventType::ModuleStateChanged, 1)
            .expect("stale ack");
        assert_eq!(
            db.offset("gateway@1", EventType::ModuleStateChanged)
                .expect("offset"),
            2,
            "a stale ack must not rewind the offset"
        );

        let remaining = db
            .events_since(2, &[EventType::ModuleStateChanged], 10)
            .expect("read");
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].seq, 3);
    }

    /// A type filter selects, it does not silently drop the other types.
    #[test]
    fn type_filtering_selects_only_the_requested_types() {
        let db = db();
        db.publish_event(&state_event("catalog", "stopped", "starting", 1))
            .expect("publish");
        let config_changed = EventEnvelope::new(
            next_ulid(),
            EventType::ConfigChanged,
            "host@1".to_string(),
            "2026-10-21T08:00:01Z".to_string(),
            String::new(),
            serde_json::Map::new(),
        );
        db.publish_event(&config_changed).expect("publish");

        let only_state = db
            .events_since(0, &[EventType::ModuleStateChanged], 10)
            .expect("read");
        assert_eq!(only_state.len(), 1);
        assert_eq!(only_state[0].envelope.kind, EventType::ModuleStateChanged);

        let only_config = db
            .events_since(0, &[EventType::ConfigChanged], 10)
            .expect("read");
        assert_eq!(only_config.len(), 1);
        assert_eq!(only_config[0].envelope.kind, EventType::ConfigChanged);
        assert_eq!(only_config[0].envelope.key, "");
    }

    /// A stored event comes back with the payload it was published with, field
    /// order intact (`preserve_order`).
    #[test]
    fn the_payload_round_trips_in_order() {
        let db = db();
        let event = state_event("catalog", "ready", "draining", 4);
        db.publish_event(&event).expect("publish");
        let stored = db
            .events_since(0, &[EventType::ModuleStateChanged], 10)
            .expect("read");
        assert_eq!(stored[0].envelope, event);
        let keys: Vec<&str> = stored[0].envelope.data.keys().map(String::as_str).collect();
        assert_eq!(keys, ["module", "from", "to", "generation"]);
    }

    /// **C8**: every activation attempt is a row, including the refusals — `04 §2` requires
    /// the update status to show *why* a package was refused, and the row is what survives
    /// the restart a user's next attempt will involve.
    #[test]
    fn swap_attempts_are_recorded_including_their_reason() {
        let db = db();
        assert!(db.swaps().expect("empty").is_empty());
        assert_eq!(db.last_swap("catalog").expect("query"), None);

        let refused = db
            .record_swap(
                "catalog",
                Some(3),
                4,
                "1.3.00",
                &"a".repeat(64),
                SwapOutcome::Refused,
                Some("签名校验失败：清单内容与公钥的签名不匹配"),
            )
            .expect("insert");
        let activated = db
            .record_swap(
                "catalog",
                Some(3),
                5,
                "1.4.00",
                &"b".repeat(64),
                SwapOutcome::Activated,
                None,
            )
            .expect("insert");
        assert!(activated > refused);

        let swaps = db.swaps().expect("swaps");
        assert_eq!(swaps.len(), 2);
        // Newest first.
        assert_eq!(swaps[0].id, activated);
        assert_eq!(swaps[0].outcome, SwapOutcome::Activated);
        assert_eq!(swaps[0].reason, None, "a clean activation has no reason");
        assert_eq!(swaps[0].from_generation, Some(3));
        assert_eq!(swaps[0].to_generation, 5);
        assert_eq!(swaps[0].version, "1.4.00");
        assert_eq!(swaps[0].module, "catalog");
        assert_eq!(swaps[0].package_sha256, "b".repeat(64));
        assert!(!swaps[0].created_at.is_empty());

        assert_eq!(swaps[1].outcome, SwapOutcome::Refused);
        assert!(swaps[1]
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("签名校验失败")));

        let last = db.last_swap("catalog").expect("query").expect("present");
        assert_eq!(last.id, activated);
        assert_eq!(db.last_swap("absent").expect("query"), None);
    }

    /// A first activation has no previous generation, which is `NULL` rather than `0` so the
    /// two cases stay distinguishable.
    #[test]
    fn a_first_activation_records_no_previous_generation() {
        let db = db();
        db.record_swap(
            "scan",
            None,
            1,
            "1.2.00",
            &"c".repeat(64),
            SwapOutcome::LaunchFailed,
            Some("新代次在 1500 毫秒内没有通过 /internal/ready"),
        )
        .expect("insert");
        let record = db.last_swap("scan").expect("query").expect("present");
        assert_eq!(record.from_generation, None);
        assert_eq!(record.to_generation, 1);
        assert_eq!(record.outcome, SwapOutcome::LaunchFailed);
    }

    /// `04 §2` row 3: "把新版本标记为坏版本，之后不再自动尝试". A second mark keeps the first
    /// reason, because the first crash is the informative one.
    #[test]
    fn a_bad_version_is_sticky_across_attempts() {
        let db = db();
        assert!(!db.is_bad_version("catalog", "2.0.00").expect("query"));
        db.mark_bad_version("catalog", "2.0.00", "第一次 crashloop")
            .expect("mark");
        assert!(db.is_bad_version("catalog", "2.0.00").expect("query"));
        // A different version of the same module is not affected.
        assert!(!db.is_bad_version("catalog", "2.0.01").expect("query"));
        // A different module with the same version is not affected either.
        assert!(!db.is_bad_version("scan", "2.0.00").expect("query"));

        db.mark_bad_version("catalog", "2.0.00", "第二次，不该覆盖")
            .expect("re-mark");
        let bad = db.bad_versions().expect("list");
        assert_eq!(bad.len(), 1);
        assert_eq!(bad[0].reason, "第一次 crashloop");
        assert_eq!(bad[0].module, "catalog");
        assert_eq!(bad[0].version, "2.0.00");
    }

    /// The `outcome` column is a closed set; a row this build cannot read is an error rather
    /// than a skipped row, because silently dropping one hides a version skew.
    #[test]
    fn an_unknown_swap_outcome_is_an_error_not_a_skipped_row() {
        let db = db();
        db.record_swap(
            "catalog",
            None,
            1,
            "1.2.00",
            &"d".repeat(64),
            SwapOutcome::Activated,
            None,
        )
        .expect("insert");
        // Write a spelling this build does not know, the way a newer host would.
        db.connection()
            .execute("UPDATE hot_swaps SET outcome = 'teleported'", [])
            .expect("update");
        let error = db
            .swaps()
            .expect_err("an unknown outcome must fail the read");
        assert!(error.to_string().contains("teleported"), "{error}");
    }

    /// Every `SwapOutcome` spelling round-trips, which is what keeps the column and the enum
    /// from drifting.
    #[test]
    fn swap_outcome_spellings_round_trip() {
        for outcome in [
            SwapOutcome::Activated,
            SwapOutcome::Refused,
            SwapOutcome::LaunchFailed,
            SwapOutcome::RolledBack,
        ] {
            assert_eq!(SwapOutcome::parse(outcome.as_str()), Some(outcome));
        }
        assert_eq!(SwapOutcome::Activated.as_str(), "activated");
        assert_eq!(SwapOutcome::parse("nonsense"), None);
    }

    /// Update records are append-only and newest-first.
    #[test]
    fn update_records_are_append_only() {
        let db = db();
        db.record_update("1.2.00", "app-package", "success", None)
            .expect("record");
        db.record_update("1.3.00", "docker-image", "pending", Some("等待重启"))
            .expect("record");
        let records = db.update_records().expect("list");
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].version, "1.3.00");
        assert_eq!(records[0].note.as_deref(), Some("等待重启"));
        assert_eq!(records[1].mode, "app-package");
    }
}
