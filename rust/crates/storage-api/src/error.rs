//! The error codes storaged returns, and the envelope it returns them in.

use serde::{Deserialize, Serialize};

/// A machine-readable storaged failure kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// The caller did not prove its module identity.
    Unauthenticated,
    /// The caller's module may not run this command.
    OwnerMismatch,
    /// The command name is not in the v1 registry.
    UnknownCommand,
    /// The command has no body here.
    NotImplemented,
    /// The request body is not the shape the command declares.
    InvalidArguments,
    /// The request body is larger than storaged accepts.
    PayloadTooLarge,
    /// The command's target does not exist.
    NotFound,
    /// The target's current state does not allow the write.
    Conflict,
    /// A scoped command arrived without a `fence`.
    FenceRequired,
    /// A scoped command arrived without a `scope`.
    ScopeRequired,
    /// An unfenced command arrived carrying `scope` or `fence`.
    UnexpectedFence,
    /// The scope string is malformed.
    InvalidScope,
    /// The arguments or the target rows belong to another library than the lease.
    ScopeMismatch,
    /// Another module holds the lease; retry shortly.
    LeaseHeld,
    /// No lease is held for the named scope.
    LeaseNotHeld,
    /// The supplied fence has been superseded.
    StaleFence,
    /// The lease expired; the holder must acquire a new one.
    LeaseExpired,
    /// A snapshot or restore has paused writes; retry when it finishes.
    MaintenanceInProgress,
    /// Too many requests are waiting for the writer; retry shortly.
    Busy,
    /// A batch mixed column groups.
    MixedOwnerBatch,
    /// The snapshot or restore path is outside the allowed directory.
    PathNotAllowed,
    /// The restore source failed verification; the live database is untouched.
    RestoreRejected,
    /// Removed movies could not be saved, so they were not removed. The message is Chinese
    /// and meant for the user.
    ArchiveFailed,
    /// `browser.db` cannot be read any more. Only `admin.restore` still works.
    DatabaseDamaged,
    /// The disk is full and nothing was changed. From `admin.restore` the message is Chinese
    /// and meant for the user.
    DiskFull,
    /// The archive exceeded [`crate::UnpackLimits`].
    ArchiveTooLarge,
    /// An archive member's type or path is not allowed.
    ArchiveMemberRejected,
    /// The idempotent schema migration failed outside its tolerance rule.
    #[serde(rename = "migration_error")]
    Migration,
    /// SQLite itself failed.
    #[serde(rename = "sqlite_error")]
    Sqlite,
    /// The filesystem failed.
    #[serde(rename = "io_error")]
    Io,
}

impl ErrorCode {
    /// The wire string, matching the serde representation.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::Unauthenticated => "unauthenticated",
            ErrorCode::OwnerMismatch => "owner_mismatch",
            ErrorCode::UnknownCommand => "unknown_command",
            ErrorCode::NotImplemented => "not_implemented",
            ErrorCode::InvalidArguments => "invalid_arguments",
            ErrorCode::PayloadTooLarge => "payload_too_large",
            ErrorCode::NotFound => "not_found",
            ErrorCode::Conflict => "conflict",
            ErrorCode::FenceRequired => "fence_required",
            ErrorCode::ScopeRequired => "scope_required",
            ErrorCode::UnexpectedFence => "unexpected_fence",
            ErrorCode::InvalidScope => "invalid_scope",
            ErrorCode::ScopeMismatch => "scope_mismatch",
            ErrorCode::LeaseHeld => "lease_held",
            ErrorCode::LeaseNotHeld => "lease_not_held",
            ErrorCode::StaleFence => "stale_fence",
            ErrorCode::LeaseExpired => "lease_expired",
            ErrorCode::MaintenanceInProgress => "maintenance_in_progress",
            ErrorCode::Busy => "busy",
            ErrorCode::MixedOwnerBatch => "mixed_owner_batch",
            ErrorCode::PathNotAllowed => "path_not_allowed",
            ErrorCode::RestoreRejected => "restore_rejected",
            ErrorCode::ArchiveFailed => "archive_failed",
            ErrorCode::DatabaseDamaged => "database_damaged",
            ErrorCode::DiskFull => "disk_full",
            ErrorCode::ArchiveTooLarge => "archive_too_large",
            ErrorCode::ArchiveMemberRejected => "archive_member_rejected",
            ErrorCode::Migration => "migration_error",
            ErrorCode::Sqlite => "sqlite_error",
            ErrorCode::Io => "io_error",
        }
    }

    /// The HTTP status this code maps to on the internal transport.
    #[must_use]
    pub fn status(self) -> u16 {
        match self {
            ErrorCode::Unauthenticated => 401,
            ErrorCode::OwnerMismatch => 403,
            ErrorCode::NotFound => 404,
            ErrorCode::PayloadTooLarge => 413,
            ErrorCode::UnknownCommand
            | ErrorCode::InvalidArguments
            | ErrorCode::FenceRequired
            | ErrorCode::ScopeRequired
            | ErrorCode::UnexpectedFence
            | ErrorCode::InvalidScope
            | ErrorCode::ScopeMismatch
            | ErrorCode::MixedOwnerBatch
            | ErrorCode::PathNotAllowed
            | ErrorCode::RestoreRejected
            | ErrorCode::ArchiveTooLarge
            | ErrorCode::ArchiveMemberRejected => 400,
            ErrorCode::Conflict
            | ErrorCode::LeaseHeld
            | ErrorCode::LeaseNotHeld
            | ErrorCode::StaleFence
            | ErrorCode::LeaseExpired
            | ErrorCode::MaintenanceInProgress => 409,
            ErrorCode::NotImplemented => 501,
            ErrorCode::Busy => 503,
            ErrorCode::DiskFull => 507,
            ErrorCode::ArchiveFailed
            | ErrorCode::DatabaseDamaged
            | ErrorCode::Migration
            | ErrorCode::Sqlite
            | ErrorCode::Io => 500,
        }
    }

    /// The detail a module answers with when storaged is unreachable
    /// (02-architecture.md section 4).
    #[must_use]
    pub fn as_unavailable_detail() -> &'static str {
        "存储服务暂不可用"
    }
}

/// A storaged failure.
///
/// On the wire the message appears twice, as `message` and as `detail`, the key every
/// other internal interface uses (CCR-009).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoragedError {
    /// The failure kind.
    pub code: ErrorCode,
    /// Diagnostic detail.
    pub message: String,
    /// Optional remediation hint for the caller.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    /// For a batch that failed after some of its transactions: how many leading entries
    /// are already stored. Send only the rest again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub committed: Option<u64>,
}

impl StoragedError {
    /// Builds an error from a code and a message.
    #[must_use]
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            hint: None,
            committed: None,
        }
    }

    /// Attaches a hint.
    #[must_use]
    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    /// A stale-fence rejection.
    #[must_use]
    pub fn stale_fence(scope: &str, supplied: u64, current: u64) -> Self {
        Self::new(
            ErrorCode::StaleFence,
            format!(
                "stale fence for scope `{scope}`: supplied {supplied}, current {current}; the holder \
                 has been superseded"
            ),
        )
    }

    /// A SQLite failure, with the underlying message preserved.
    #[must_use]
    pub fn sqlite(message: impl std::fmt::Display) -> Self {
        Self::new(ErrorCode::Sqlite, message.to_string())
    }

    /// A filesystem failure, with the underlying message preserved.
    #[must_use]
    pub fn io(message: impl std::fmt::Display) -> Self {
        Self::new(ErrorCode::Io, message.to_string())
    }

    /// The HTTP status for this error.
    #[must_use]
    pub fn status(&self) -> u16 {
        self.code.status()
    }
}

impl std::fmt::Display for StoragedError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for StoragedError {}
