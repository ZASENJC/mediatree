//! `storaged` — the only writer of `data/browser.db` (task card D3).
//!
//! `docs/rust-refactor/02-architecture.md` §1 puts storaged in the resident core
//! next to host and gateway, and §2.1 gives it exactly one job: "唯一写者：命令、
//! 批量事务、租约、快照与恢复", with no external route. `03-contracts.md` §4 is
//! the contract; this crate implements it.
//!
//! # The five pieces
//!
//! | module | responsibility |
//! |---|---|
//! | [`writer`] | the one connection, `BEGIN IMMEDIATE` short transactions |
//! | [`lease`] | scopes, monotonic fences, the `409 stale_fence` gate |
//! | [`commands`] | the command bodies D3 landed first, transcribed from the frozen Python |
//! | [`catalog`] | the fourteen `catalog` write commands (D3b), including DIFF-019 / DIFF-030 |
//! | [`admin`] | `admin.snapshot` / `admin.restore` (DIFF-002 / 007 / 066 / 067) |
//! | [`service`] | dispatch, batching, and the maintenance path |
//! | [`log`] | structured JSON lines and the counters `/internal/metrics` exposes |
//!
//! plus [`http`], the internal UDS server that exposes `POST /cmd/<name>` and
//! `POST /batch`.
//!
//! # The three defects this card exists to prevent
//!
//! 1. **F-06** (`specs/backup.md` §4): restoring while any connection is alive
//!    left the old `-wal` in place, and SQLite applied it to the new database →
//!    `database disk image is malformed`. [`admin::Admin::restore`] takes the
//!    global maintenance lease, closes the writer, verifies a *copy*, swaps
//!    atomically, deletes `-wal`/`-shm`, and reopens. The three reproductions
//!    (`min_hold`, `scan_restore`, `page_size_mismatch`) are regression tests.
//! 2. **DIFF-067**: Python copied the upload over `browser.db` and only then
//!    validated it, so a garbage or zero-byte upload destroyed the live database.
//!    Verification now happens on the copy, before any rename.
//! 3. **DIFF-066**: Python unpacked archives with no size ceiling (51 KB → 50 MiB
//!    measured). [`storage_api::UnpackLimits`] is checked against the declared
//!    member list before a byte is written.
//!
//! # Red lines
//!
//! * Red line 3 (SQL only in the storage layer): this crate is one of the three
//!   allowed roots; `storage-api` holds no statement text at all.
//! * Red line 4 (no process-global mutable state): the writer and the lease
//!   registry are fields of [`Service`], and both are rebuilt empty on restart —
//!   which is safe here because a storaged restart also stops every client it was
//!   fencing (ADR-005: the host supervises it as a core service).
//! * Red line 5 (no direct `std::process` or `reqwest`): this crate has neither
//!   dependency. The only outside-world calls are `std::fs`, which the storage
//!   layer must have — it owns the database file.

#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rust_2018_idioms)]

pub mod admin;
pub mod catalog;
pub mod commands;
pub mod error;
pub mod http;
pub mod lease;
pub mod log;
pub mod service;
pub mod writer;

pub use error::{ApiFailure, ApiResult, ErrorBody, StoragedError};
pub use lease::{LeaseRegistry, SharedLeases, DEFAULT_TTL_MS, MAX_TTL_MS, MIN_TTL_MS};
pub use service::{LeaseAction, Service, ServiceConfig};
pub use storage_api::ErrorCode;
pub use storage_api::MAINTENANCE_SCOPE;
pub use writer::{TransactionInfo, Writer};

/// The default database file name inside the data directory.
///
/// `config.py:88-89` builds `db_path` as `<data_dir>/browser.db`;
/// `05-data-compat.md` §6 keeps that layout. Exported so tests and the host do not
/// hard-code it.
pub const DATABASE_FILE: &str = "browser.db";

/// The database's write-ahead log, which a restore must delete (DIFF-007).
pub const WAL_SUFFIX: &str = "-wal";

/// The database's shared-memory file, which a restore must delete (DIFF-007).
pub const SHM_SUFFIX: &str = "-shm";
