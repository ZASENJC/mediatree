//! The error codes storaged returns, and the envelope it returns them in.
//!
//! Two different envelopes meet here and must not be confused:
//!
//! | layer | shape | source |
//! |---|---|---|
//! | module → gateway (external HTTP) | `{"detail": …, "code": …}` | 03-contracts.md §1.1 |
//! | gateway → storaged (internal UDS) | `{"code": …, "message": …, "hint": …}` | this module |
//!
//! Storaged has no external route (`02-architecture.md` §2.1: "无对外路由"), so
//! its own envelope is the internal one. The only case where the two touch is the
//! degradation contract: when storaged is down, modules answer the external
//! `503 {"detail": "存储服务暂不可用", "code": "storage_unavailable"}` themselves, and
//! [`ErrorCode::as_unavailable_detail`] gives them the exact string so every
//! module says it the same way.

use serde::{Deserialize, Serialize};

/// A machine-readable storaged failure kind.
///
/// The status mapping is part of the contract, not an implementation detail:
/// 03 §4.1 fixes `409` for a stale fence, and the acceptance criteria for D3 is
/// literally "过期 fence 被拒绝（409）".
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// The command name is not in the v1 registry. `400`.
    UnknownCommand,
    /// The command exists but its owning card has not landed it. `501`.
    NotImplemented,
    /// The request body is not the shape the command declares. `400`.
    InvalidArguments,
    /// A scoped command arrived without a `fence`. `400` — a client bug, and one
    /// that must never be read as fence `0`.
    FenceRequired,
    /// A scoped command arrived without a `scope`. `400`.
    ScopeRequired,
    /// An unfenced command arrived carrying `scope`/`fence`. `400`.
    UnexpectedFence,
    /// No lease is held for the named scope. `409`.
    LeaseNotHeld,
    /// The supplied fence is older than the scope's current fence. `409`.
    ///
    /// 03 §4.1: "storaged 发现 fence 比当前值小就拒绝执行（`409 {"code": "stale_fence"}`）".
    StaleFence,
    /// The lease expired; the holder must acquire a new one. `409`.
    LeaseExpired,
    /// The global maintenance lease is held by `admin.restore`, so every writer
    /// is paused. `409` (DIFF-007).
    MaintenanceInProgress,
    /// The scope string is malformed. `400`.
    InvalidScope,
    /// A batch mixed column groups. `400`.
    MixedOwnerBatch,
    /// The caller's module is not the command's owner. `403`.
    OwnerMismatch,
    /// The snapshot or restore path escapes the data directory. `400`.
    PathNotAllowed,
    /// The restore source failed verification (`integrity_check`, schema, page
    /// size). `400` — and the live database is untouched (DIFF-067).
    RestoreRejected,
    /// The archive exceeded [`crate::UnpackLimits`] (DIFF-066). `400`.
    ArchiveTooLarge,
    /// An archive member's type or path is not allowed. `400`.
    ArchiveMemberRejected,
    /// The idempotent schema migration failed outside its tolerance rule. `500`.
    Migration,
    /// SQLite itself failed. `500`.
    Sqlite,
    /// The filesystem failed. `500`.
    Io,
}

impl ErrorCode {
    /// The wire string, matching the serde representation.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::UnknownCommand => "unknown_command",
            ErrorCode::NotImplemented => "not_implemented",
            ErrorCode::InvalidArguments => "invalid_arguments",
            ErrorCode::FenceRequired => "fence_required",
            ErrorCode::ScopeRequired => "scope_required",
            ErrorCode::UnexpectedFence => "unexpected_fence",
            ErrorCode::LeaseNotHeld => "lease_not_held",
            ErrorCode::StaleFence => "stale_fence",
            ErrorCode::LeaseExpired => "lease_expired",
            ErrorCode::MaintenanceInProgress => "maintenance_in_progress",
            ErrorCode::InvalidScope => "invalid_scope",
            ErrorCode::MixedOwnerBatch => "mixed_owner_batch",
            ErrorCode::OwnerMismatch => "owner_mismatch",
            ErrorCode::PathNotAllowed => "path_not_allowed",
            ErrorCode::RestoreRejected => "restore_rejected",
            ErrorCode::ArchiveTooLarge => "archive_too_large",
            ErrorCode::ArchiveMemberRejected => "archive_member_rejected",
            ErrorCode::Migration => "migration_error",
            ErrorCode::Sqlite => "sqlite_error",
            ErrorCode::Io => "io_error",
        }
    }

    /// The HTTP status this code maps to over the internal UDS transport.
    #[must_use]
    pub fn status(self) -> u16 {
        match self {
            ErrorCode::OwnerMismatch => 403,
            ErrorCode::UnknownCommand
            | ErrorCode::InvalidArguments
            | ErrorCode::FenceRequired
            | ErrorCode::ScopeRequired
            | ErrorCode::UnexpectedFence
            | ErrorCode::InvalidScope
            | ErrorCode::MixedOwnerBatch
            | ErrorCode::PathNotAllowed
            | ErrorCode::RestoreRejected
            | ErrorCode::ArchiveTooLarge
            | ErrorCode::ArchiveMemberRejected => 400,
            ErrorCode::LeaseNotHeld
            | ErrorCode::StaleFence
            | ErrorCode::LeaseExpired
            | ErrorCode::MaintenanceInProgress => 409,
            ErrorCode::NotImplemented => 501,
            ErrorCode::Migration | ErrorCode::Sqlite | ErrorCode::Io => 500,
        }
    }

    /// The external `503` detail a module uses when storaged is unreachable.
    ///
    /// 02-architecture.md §4 fixes this string for the degradation table:
    /// `{"detail": "存储服务暂不可用", "code": "storage_unavailable"}`. Keeping the
    /// literal here means every module copies it from one place and a reviewer
    /// can grep for it.
    #[must_use]
    pub fn as_unavailable_detail() -> &'static str {
        "存储服务暂不可用"
    }
}

/// A storaged failure: code, English message, optional Chinese-safe hint.
///
/// The message stays English (06 red line 9: "代码标识符、日志、错误码保留
/// English"). User-facing Chinese text belongs to the module that translates this
/// into the external envelope; the one exception is
/// [`ErrorCode::as_unavailable_detail`], which *is* the external text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoragedError {
    /// The failure kind.
    pub code: ErrorCode,
    /// English diagnostic detail.
    pub message: String,
    /// Optional remediation hint for the caller.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl StoragedError {
    /// Builds an error from a code and a message.
    #[must_use]
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            hint: None,
        }
    }

    /// Attaches a hint.
    #[must_use]
    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    /// A stale-fence rejection, the one error with a fixed detail shape.
    ///
    /// Kept as a constructor because both the lease check and the batch path
    /// produce it, and the two must report the same numbers for a test to be
    /// able to assert "the old writer was rejected, and it was told why".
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

    /// An filesystem failure, with the underlying message preserved.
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
