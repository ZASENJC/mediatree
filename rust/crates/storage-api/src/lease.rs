//! Leases and fencing (03-contracts.md §4.1).
//!
//! > `lease.acquire {scope: "library:<media_root>", holder: "<module>@<gen>", ttl_ms}`
//! > → `{fence: u64}`; `lease.renew`; `lease.release`.
//! > 所有带 `scope` 的命令都必须携带 `fence`。storaged 发现 fence 比当前值小就
//! > 拒绝执行（`409 {"code": "stale_fence"}`）。这样旧代次或卡死的进程即使恢复
//! > 过来，也写不进数据。
//!
//! Three properties make the mechanism do what that paragraph says, and each one
//! is a type-level decision in this module rather than a runtime convention:
//!
//! 1. **A fence is a [`Fence`], not a `u64`.** A raw integer can be defaulted to
//!    `0`, compared with `<` against a missing value, or deserialized from a
//!    string when the caller is sloppy. The newtype has one constructor,
//!    [`Fence::new`], and no `Default`, so "no fence supplied" cannot silently
//!    become fence zero.
//! 2. **A scope is a parsed [`Scope`], not a string.** Two spellings of the same
//!    library (`/media/anime` with and without a trailing slash) must not become
//!    two leases, because that would let two writers hold "the same" library.
//!    [`Scope::parse`] normalizes the path component and rejects the shapes 03
//!    §4.1 does not define.
//! 3. **Fences only ever increase.** The value is per scope and monotonic:
//!    acquiring always yields `previous + 1`, never a reused number, even after
//!    the previous holder released the lease or let it expire. A reused fence
//!    would cure the very thing fencing exists to prevent — a hung process
//!    waking up and writing with a number that is current again.
//!
//! # Why a released lease does not reset the fence
//!
//! `lease.release` clears the *holder*, not the *fence*. If releasing reset the
//! counter, this sequence would corrupt data: generation 1 acquires (fence 1),
//! releases, generation 2 acquires (fence 1 again), a request from the hung
//! generation 1 arrives carrying fence 1 → accepted, because the numbers match.
//! Keeping the counter monotonic across releases makes the stale writer's fence
//! strictly older than the current value, which is exactly the `409` condition.

use serde::{Deserialize, Serialize};

use crate::error::{ErrorCode, StoragedError};

/// The longest scope string storaged accepts.
///
/// Sized for `library:<media_root>` where a media root is a real path: Linux
/// `PATH_MAX` is 4096, so 4200 leaves room for the prefix and change. A longer
/// scope is rejected rather than truncated, because truncation would map two
/// distinct libraries onto one lease.
pub const SCOPE_MAX_LEN: usize = 4200;

/// A monotonic, per-scope write authorization number (03 §4.1).
///
/// Deliberately not `Copy`-from-`u64`: the only way to get one is to have been
/// granted it by [`crate::LeaseGrant`] or to construct it explicitly with
/// [`Fence::new`] in a test. Neither `Default` nor a `From<u64>` conversion
/// exists, so a missing fence is a compile error in client code and a
/// [`ErrorCode::FenceRequired`] rejection on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Fence(u64);

impl Fence {
    /// The first fence a scope hands out.
    ///
    /// `1`, not `0`: `0` is reserved for "this scope has never had a holder", so
    /// a request carrying a real fence can never compare equal to the initial
    /// state of a scope that was just created.
    pub const FIRST: Fence = Fence(1);

    /// Constructs a fence from a wire value.
    #[must_use]
    pub fn new(value: u64) -> Self {
        Fence(value)
    }

    /// The wire value.
    #[must_use]
    pub fn value(self) -> u64 {
        self.0
    }

    /// The next fence, saturating instead of wrapping.
    ///
    /// Wrapping would be catastrophic rather than merely wrong: a scope that
    /// reached `u64::MAX` would hand out `0` next, and every stale writer would
    /// be *newer* than the current holder. Saturating keeps the ordering intact;
    /// at 10^19 acquisitions the practical answer is "restart storaged", and the
    /// lease code logs that condition instead of pretending it worked.
    #[must_use]
    pub fn next(self) -> Self {
        Fence(self.0.saturating_add(1))
    }
}

impl std::fmt::Display for Fence {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

/// A validated lease scope.
///
/// 03 §4.1 defines exactly one shape: `library:<media_root>`, plus the global
/// maintenance scope this card adds for `admin.snapshot` / `admin.restore`
/// (DIFF-007 names the lease but not a spelling). Everything else is rejected, so
/// a module cannot invent `global` or `*` and take a lease nobody else knows to
/// wait for.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Scope(String);

/// The prefix of a per-library scope.
const LIBRARY_PREFIX: &str = "library:";

impl Scope {
    /// A scope for one media root.
    ///
    /// The root is normalized the way the rest of the system compares paths:
    /// backslashes become slashes, trailing slashes are dropped, and an empty
    /// root becomes `/` so that a library mounted at the filesystem root still
    /// gets a stable, distinct scope.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::InvalidScope`] when the normalized result is too long or
    /// contains a control character (a scope ends up in logs and in the
    /// `runtime.db` audit trail, so a newline in it is a log-injection vector).
    pub fn library(media_root: &str) -> Result<Self, StoragedError> {
        let normalized = normalize_root(media_root);
        Self::from_raw(format!("{LIBRARY_PREFIX}{normalized}"))
    }

    /// The global maintenance scope.
    #[must_use]
    pub fn maintenance() -> Self {
        Scope("admin:maintenance".to_owned())
    }

    /// Parses a scope from the wire.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::InvalidScope`] for an unknown shape, an empty body, an
    /// over-long string, or a control character.
    pub fn parse(text: &str) -> Result<Self, StoragedError> {
        let illegal = |reason: &str| {
            StoragedError::new(
                ErrorCode::InvalidScope,
                format!("invalid lease scope `{text}`: {reason}"),
            )
            .with_hint("v1 scopes are `library:<media_root>` and `admin:maintenance`")
        };

        if text.len() > SCOPE_MAX_LEN {
            return Err(illegal("longer than the maximum scope length"));
        }
        if text.chars().any(char::is_control) {
            return Err(illegal("contains a control character"));
        }
        if text == "admin:maintenance" {
            return Ok(Scope::maintenance());
        }
        let Some(root) = text.strip_prefix(LIBRARY_PREFIX) else {
            return Err(illegal("unknown scope kind"));
        };
        if root.is_empty() {
            return Err(illegal("empty media root"));
        }
        // Re-normalize so `library:/media/x/` and `library:/media/x` are one
        // lease rather than two.
        Scope::library(root)
    }

    /// The wire form.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The wire form, owned.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }

    /// Whether this is the global maintenance scope.
    #[must_use]
    pub fn is_maintenance(&self) -> bool {
        self.0 == "admin:maintenance"
    }

    /// The media root, for `library:` scopes.
    #[must_use]
    pub fn media_root(&self) -> Option<&str> {
        self.0.strip_prefix(LIBRARY_PREFIX)
    }

    fn from_raw(raw: String) -> Result<Self, StoragedError> {
        if raw.len() > SCOPE_MAX_LEN {
            return Err(StoragedError::new(
                ErrorCode::InvalidScope,
                format!(
                    "lease scope is {} bytes, the maximum is {SCOPE_MAX_LEN}",
                    raw.len()
                ),
            ));
        }
        if raw.chars().any(char::is_control) {
            return Err(StoragedError::new(
                ErrorCode::InvalidScope,
                "lease scope must not contain control characters",
            ));
        }
        Ok(Scope(raw))
    }
}

impl std::fmt::Display for Scope {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Normalizes a media root for scope comparison.
///
/// Mirrors how the scan and catalog modules key their own per-root state: no
/// trailing slash, forward slashes only, and `/` for the root mount. It is
/// intentionally not a filesystem canonicalization — resolving symlinks would
/// alias two mounts that the user sees as separate libraries, and a media root
/// that is temporarily unavailable must keep the scope it had before.
fn normalize_root(media_root: &str) -> String {
    let slashed = media_root.replace('\\', "/");
    let trimmed = slashed.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_owned()
    } else if trimmed.starts_with('/') {
        trimmed.to_owned()
    } else {
        // A relative root is kept verbatim apart from the slash normalization;
        // rejecting it here would break tests that use `media/library`, and the
        // scan module is the one that decides whether a relative root is legal.
        trimmed.to_owned()
    }
}

/// A lease acquisition request: `lease.acquire`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseAcquire {
    /// The scope to hold.
    pub scope: String,
    /// The holder identity, `<module>@<gen>` (03 §4.1).
    pub holder: String,
    /// Time to live in milliseconds.
    pub ttl_ms: u64,
}

/// The result of `lease.acquire`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseGrant {
    /// The wire scope, normalized.
    pub scope: String,
    /// The fence the holder must send with every scoped command.
    pub fence: Fence,
    /// Absolute expiry, in Unix milliseconds, for the holder's own scheduling.
    ///
    /// Storaged does not trust this value when validating — it keeps its own
    /// clock reading — but a client that renews at `expires_at_ms - ttl/2` does
    /// not have to guess the server's clock skew.
    pub expires_at_ms: u64,
    /// `true` when the previous holder had already expired, so the caller knows
    /// it took over rather than waited. Audit material for the scan module.
    pub took_over: bool,
}

/// A lease renewal request: `lease.renew`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseRenew {
    /// The scope.
    pub scope: String,
    /// The fence the holder was granted.
    pub fence: Fence,
    /// The new time to live, in milliseconds.
    pub ttl_ms: u64,
}

/// A lease release request: `lease.release`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseRelease {
    /// The scope.
    pub scope: String,
    /// The fence the holder was granted.
    pub fence: Fence,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fence_starts_at_one_and_never_reuses_zero() {
        assert_eq!(Fence::FIRST.value(), 1);
        assert_eq!(Fence::FIRST.next().value(), 2);
    }

    #[test]
    fn fence_saturates_instead_of_wrapping() {
        // Wrapping to zero would make every stale writer newer than the holder.
        let top = Fence::new(u64::MAX);
        assert_eq!(top.next().value(), u64::MAX);
        assert!(top.next() >= top);
    }

    #[test]
    fn scope_normalizes_trailing_slashes_to_one_lease() {
        let a = Scope::library("/media/anime").expect("scope");
        let b = Scope::library("/media/anime/").expect("scope");
        let c = Scope::library("/media/anime///").expect("scope");
        assert_eq!(a, b);
        assert_eq!(b, c);
        assert_eq!(a.as_str(), "library:/media/anime");
    }

    #[test]
    fn scope_normalizes_backslashes() {
        let windows = Scope::library("C:\\media\\anime").expect("scope");
        assert_eq!(windows.media_root(), Some("C:/media/anime"));
    }

    #[test]
    fn empty_root_becomes_the_filesystem_root() {
        let root = Scope::library("").expect("scope");
        assert_eq!(root.as_str(), "library:/");
        // Not an error: a library mounted at `/` is unusual but representable,
        // and `library:` with no body (the actually-invalid shape) is rejected
        // by `parse` below.
        assert!(Scope::parse("library:").is_err());
    }

    #[test]
    fn maintenance_scope_round_trips() {
        let scope = Scope::parse("admin:maintenance").expect("scope");
        assert!(scope.is_maintenance());
        assert_eq!(scope, Scope::maintenance());
        assert!(scope.media_root().is_none());
    }

    #[test]
    fn unknown_scope_kinds_are_rejected() {
        for text in [
            "",
            "global",
            "library",
            "catalog:main",
            "admin:",
            "LIBRARY:/x",
        ] {
            assert!(
                Scope::parse(text).is_err(),
                "`{text}` must not parse as a scope"
            );
        }
    }

    #[test]
    fn control_characters_are_rejected() {
        assert!(Scope::library("/media/ani\nme").is_err());
        assert!(Scope::parse("library:/media/a\u{0}b").is_err());
    }
}
