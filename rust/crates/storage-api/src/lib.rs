//! `storage-api` — the storaged command contract (task card D3).
//!
//! `docs/rust-refactor/03-contracts.md` §4 is the normative text. This crate is
//! its *shape* half: the transport envelope, the lease/fence rules, the command
//! registry, and the payloads of the two administrative commands. The
//! *behaviour* half is `services/storaged`, the only writer of `data/browser.db`
//! (ADR-006).
//!
//! | item | contract |
//! |---|---|
//! | [`CommandName`] / [`COMMANDS`] | the closed command registry (§4.2) |
//! | [`Scope`] / [`Fence`] | leases and fencing (§4.1) |
//! | [`CmdRequest`] / [`BatchRequest`] | `POST /cmd/<name>` and `POST /batch` (§4) |
//! | [`ErrorCode`] / [`StoragedError`] | `409 stale_fence` and the rest |
//! | [`SnapshotRequest`] / [`RestoreRequest`] | `admin.snapshot` / `admin.restore` (§4.2) |
//! | [`RestorePolicy`] | the DIFF-066 unpack limits and the DIFF-067 order |
//!
//! # Three rules this crate encodes
//!
//! 1. **A fenced command without a fence is a protocol error, not a default.**
//!    03 §4.1: "所有带 `scope` 的命令都必须携带 `fence`". [`CommandSpec`] carries
//!    the per-command answer, and both the request builders and storaged validate
//!    against it. A missing fence is rejected with [`ErrorCode::FenceRequired`]
//!    rather than defaulted to `0`: `0` is the legitimate fence of the first
//!    lease holder on a fresh scope, so "absent" and "zero" must not collapse.
//! 2. **A batch is one transaction and one owner.** §4.2 assigns every command to
//!    a column group, and only that group's module may call it; a `POST /batch`
//!    naming two owners is rejected before any statement runs, and the whole
//!    batch commits or rolls back as a unit (200 entries per commit by default).
//! 3. **The two admin commands take the global maintenance lease.** [`MAINTENANCE_SCOPE`]
//!    is that scope. DIFF-007's "全局维护租约 → 暂停写入 → …" is implemented in
//!    storaged; this crate only names it, so a client cannot invent a scope that
//!    bypasses it.
//!
//! # No SQL, no SQLite
//!
//! Red line 3 of `06-collaboration.md` allows `rusqlite` and statement text only
//! in `services/storaged`, `crates/mt-store` and `services/host`.
//! `cargo xtask check-sql` scans this crate like any other non-storage crate by
//! matching keywords on each source line, so this crate holds no statement text,
//! not even in a doc comment.

#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rust_2018_idioms)]

mod command;
mod error;
mod lease;
mod restore;

pub use command::{
    BatchEntry, BatchRequest, CmdRequest, CmdResponse, CommandName, CommandSpec, LeaseRequirement,
    Owner, RowEffect, COMMANDS,
};
pub use error::{ErrorCode, StoragedError};
pub use lease::{Fence, LeaseAcquire, LeaseGrant, LeaseRelease, LeaseRenew, Scope, SCOPE_MAX_LEN};
pub use restore::{
    ArchiveMember, CountSummary, RestorePolicy, RestoreReport, RestoreRequest, SnapshotReport,
    SnapshotRequest, UnpackLimits, VerifyReport,
};

/// The HTTP path prefix for single commands (`POST /cmd/<name>`).
///
/// Exported so a future `sdk` client and the storaged router cannot drift: a
/// typo in one of them would otherwise surface as a 404 at runtime instead of a
/// compile error.
pub const CMD_PREFIX: &str = "/cmd/";

/// The HTTP path for batches (`POST /batch`), 03 §4.
pub const BATCH_PATH: &str = "/batch";

/// Default number of batch entries committed per transaction.
///
/// 03 §4: "批量命令按设定的条数分批提交（默认 200 条一批）". A batch larger than
/// this is split into several transactions *of the same batch*, so a 1000-entry
/// batch is five commits rather than one long write lock.
pub const DEFAULT_BATCH_CHUNK: usize = 200;

/// The lease scope of the global maintenance window (`admin.snapshot`,
/// `admin.restore`).
///
/// It is deliberately a scope of its own rather than a library scope: a restore
/// must stop **every** writer, not just the one that happens to hold
/// `library:<root>`. Storaged treats a held maintenance lease as a veto on every
/// other fenced command, which is what makes DIFF-007's "暂停写入" enforceable
/// instead of advisory.
pub const MAINTENANCE_SCOPE: &str = "admin:maintenance";
