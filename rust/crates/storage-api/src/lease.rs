//! Leases and fencing (03-contracts.md section 4.1).
//!
//! `lease.acquire` answers with a fence; every scoped command carries it back. A fence is
//! issued once and never again, so a process that lost its lease cannot write even if it
//! wakes up much later.

use serde::{Deserialize, Serialize};

use crate::error::{ErrorCode, StoragedError};

/// The longest scope string storaged accepts: `PATH_MAX` plus the prefix.
pub const SCOPE_MAX_LEN: usize = 4200;

/// A write authorization number. There is no default, so a missing fence cannot turn
/// into fence zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Fence(u64);

impl Fence {
    /// Wraps a wire value.
    #[must_use]
    pub fn new(value: u64) -> Self {
        Fence(value)
    }

    /// The wire value.
    #[must_use]
    pub fn value(self) -> u64 {
        self.0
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
            .with_hint("a scope is `library:<media_root>`")
        };

        if text.len() > SCOPE_MAX_LEN {
            return Err(illegal("longer than the maximum scope length"));
        }
        if text.chars().any(char::is_control) {
            return Err(illegal("contains a control character"));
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
    } else {
        trimmed.to_owned()
    }
}

/// A lease acquisition request: `lease.acquire`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseAcquire {
    /// The scope to hold.
    pub scope: String,
    /// `<module>@<gen>`; a verified caller identity takes precedence.
    #[serde(default)]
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
    pub expires_at_ms: u64,
    /// Whether an unreleased lease was replaced.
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
    fn unknown_scope_kinds_are_rejected() {
        for text in [
            "",
            "global",
            "library",
            "catalog:main",
            "admin:maintenance",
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
