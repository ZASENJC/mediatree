//! The storaged command contract: envelopes, leases, the command registry, typed
//! arguments and the payloads of the administrative commands.
//!
//! No statement text may appear here, not even in comments: `cargo xtask check-sql`
//! scans this crate like any module.

#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rust_2018_idioms)]

pub mod args;
mod command;
mod envelope;
mod error;
mod lease;
mod restore;

pub use command::{CommandName, CommandSpec, LeaseRequirement, Owner, COMMANDS};
pub use envelope::{BatchEntry, BatchRequest, CmdRequest, CmdResponse, RowEffect};
pub use error::{ErrorCode, StoragedError};
pub use lease::{Fence, LeaseAcquire, LeaseGrant, LeaseRelease, LeaseRenew, Scope, SCOPE_MAX_LEN};
pub use restore::{
    ArchiveMember, CountSummary, RestoreReport, RestoreRequest, SnapshotReport, SnapshotRequest,
    UnpackLimits, VerifyReport, DAMAGED_SUFFIX,
};

/// The HTTP path prefix for single commands (`POST /cmd/<name>`).
pub const CMD_PREFIX: &str = "/cmd/";

/// The HTTP path for batches.
pub const BATCH_PATH: &str = "/batch";

/// Default number of batch entries committed per transaction.
pub const DEFAULT_BATCH_CHUNK: usize = 200;

/// Most rows one `scan.upsert_movies` may carry, so that one command cannot hold the
/// write lock for long.
pub const MAX_UPSERT_ITEMS: usize = 1000;

/// Most rows one `scan.move_movies` may carry. Files that swapped names have to move together.
pub const MAX_MOVES: usize = 10_000;
