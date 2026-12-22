//! The lease table: at most one process writes a library's scanned data at a time
//! (03-contracts.md section 4.1).
//!
//! Fences come from one counter for all scopes, starting at a random high value on
//! every boot. So a number is never issued twice, a request left over from before a
//! restart matches nothing, and a released scope needs no row to remember its fence.

use std::collections::BTreeMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use storage_api::{ErrorCode, Fence, LeaseGrant, Scope, StoragedError};

use crate::auth::Caller;

/// Default lease lifetime.
pub const DEFAULT_TTL_MS: u64 = 60_000;
/// Shortest accepted lifetime.
pub const MIN_TTL_MS: u64 = 1_000;
/// Longest accepted lifetime.
pub const MAX_TTL_MS: u64 = 10 * 60_000;

/// Low bits left for counting within one boot; the whole fence stays below 2^53 so that
/// any JSON reader keeps it exact.
const COUNTER_BITS: u32 = 20;

#[derive(Debug, Clone)]
struct Lease {
    holder: Caller,
    fence: Fence,
    expires_at: Instant,
}

/// Every live lease.
#[derive(Debug)]
pub struct LeaseRegistry {
    last_fence: u64,
    leases: BTreeMap<Scope, Lease>,
}

impl LeaseRegistry {
    /// Builds an empty table with a random fence base.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::Io`] when the system has no randomness to give.
    pub fn new() -> Result<Self, StoragedError> {
        let mut epoch = [0; 4];
        getrandom::fill(&mut epoch).map_err(StoragedError::io)?;
        Ok(Self::with_epoch(u32::from_le_bytes(epoch)))
    }

    /// Builds an empty table for a known boot epoch.
    #[must_use]
    pub fn with_epoch(epoch: u32) -> Self {
        Self {
            last_fence: u64::from(epoch) << COUNTER_BITS,
            leases: BTreeMap::new(),
        }
    }

    /// Takes `scope` for `holder`.
    ///
    /// A module replaces its own lease, which is how a restarted process recovers from a
    /// crash. The live lease of another module, or of a newer generation of the same one,
    /// has to be released or expire first; after that an older generation may write again,
    /// because the host rolls back to it when a new version crashes.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::LeaseHeld`], or [`ErrorCode::InvalidArguments`] for a bad lifetime.
    pub fn acquire(
        &mut self,
        scope: &Scope,
        holder: &Caller,
        ttl_ms: u64,
    ) -> Result<LeaseGrant, StoragedError> {
        let ttl = validate_ttl(ttl_ms)?;
        let now = Instant::now();
        let previous = self.leases.get(scope);
        if let Some(lease) = previous {
            let own = lease.holder.module == holder.module
                && lease.holder.generation <= holder.generation;
            if lease.expires_at > now && !own {
                return Err(StoragedError::new(
                    ErrorCode::LeaseHeld,
                    format!("`{}` is writing `{scope}`", lease.holder),
                )
                .with_hint("retry shortly"));
            }
        }
        let took_over = previous.is_some();
        self.leases.retain(|_, lease| lease.expires_at > now);
        self.last_fence += 1;
        let fence = Fence::new(self.last_fence);
        self.leases.insert(
            scope.clone(),
            Lease {
                holder: holder.clone(),
                fence,
                expires_at: now + ttl,
            },
        );
        Ok(LeaseGrant {
            scope: scope.as_str().to_owned(),
            fence,
            expires_at_ms: unix_millis() + ttl_ms,
            took_over,
        })
    }

    /// Extends a live lease and returns its new expiry in Unix milliseconds.
    ///
    /// # Errors
    ///
    /// Same as [`LeaseRegistry::authorize`], plus a bad lifetime.
    pub fn renew(
        &mut self,
        scope: &Scope,
        fence: Fence,
        caller: Option<&Caller>,
        ttl_ms: u64,
    ) -> Result<u64, StoragedError> {
        let ttl = validate_ttl(ttl_ms)?;
        self.authorize(scope, fence, caller)?;
        if let Some(lease) = self.leases.get_mut(scope) {
            lease.expires_at = Instant::now() + ttl;
        }
        Ok(unix_millis() + ttl_ms)
    }

    /// Gives a lease back.
    ///
    /// # Errors
    ///
    /// Same as [`LeaseRegistry::authorize`].
    pub fn release(
        &mut self,
        scope: &Scope,
        fence: Fence,
        caller: Option<&Caller>,
    ) -> Result<(), StoragedError> {
        self.authorize(scope, fence, caller)?;
        self.leases.remove(scope);
        Ok(())
    }

    /// Checks that `fence` is the live lease of `scope`, held by `caller`.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::LeaseNotHeld`], [`ErrorCode::StaleFence`] or
    /// [`ErrorCode::LeaseExpired`].
    pub fn authorize(
        &self,
        scope: &Scope,
        fence: Fence,
        caller: Option<&Caller>,
    ) -> Result<(), StoragedError> {
        let not_held = || {
            StoragedError::new(
                ErrorCode::LeaseNotHeld,
                format!("this request holds no lease on `{scope}`"),
            )
            .with_hint("acquire a new lease")
        };
        let lease = self.leases.get(scope).ok_or_else(not_held)?;
        if fence < lease.fence {
            return Err(StoragedError::stale_fence(
                scope.as_str(),
                fence.value(),
                lease.fence.value(),
            ));
        }
        if fence > lease.fence || caller.is_some_and(|caller| *caller != lease.holder) {
            return Err(not_held());
        }
        if lease.expires_at <= Instant::now() {
            return Err(StoragedError::new(
                ErrorCode::LeaseExpired,
                format!("the lease on `{scope}` expired"),
            )
            .with_hint("acquire a new lease"));
        }
        Ok(())
    }

    /// Drops every lease. After a restore the row ids their holders remember may name
    /// other movies.
    pub fn revoke_all(&mut self) {
        self.leases.clear();
    }

    /// The number of leases in the table.
    #[must_use]
    pub fn len(&self) -> usize {
        self.leases.len()
    }

    /// Whether nothing is leased.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.leases.is_empty()
    }
}

fn validate_ttl(ttl_ms: u64) -> Result<Duration, StoragedError> {
    if !(MIN_TTL_MS..=MAX_TTL_MS).contains(&ttl_ms) {
        return Err(StoragedError::new(
            ErrorCode::InvalidArguments,
            format!("ttl_ms {ttl_ms} is outside {MIN_TTL_MS}..={MAX_TTL_MS}"),
        ));
    }
    Ok(Duration::from_millis(ttl_ms))
}

fn unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn library(root: &str) -> Scope {
        Scope::library(root).unwrap()
    }

    fn take(table: &mut LeaseRegistry, scope: &Scope, holder: &Caller) -> Fence {
        table.acquire(scope, holder, DEFAULT_TTL_MS).unwrap().fence
    }

    #[test]
    fn a_fence_is_never_issued_twice() {
        let mut table = LeaseRegistry::with_epoch(7);
        let (scope, scan) = (library("/a"), Caller::new("scan", 1));
        let first = take(&mut table, &scope, &scan);
        table.release(&scope, first, Some(&scan)).unwrap();
        assert!(table.is_empty(), "a released scope keeps no row");
        let second = take(&mut table, &scope, &scan);
        let elsewhere = take(&mut table, &library("/b"), &scan);
        assert!(first < second && second < elsewhere);
        let error = table.authorize(&scope, first, Some(&scan)).unwrap_err();
        assert_eq!(error.code, ErrorCode::StaleFence);
    }

    #[test]
    fn a_request_from_before_a_restart_never_matches() {
        let scan = Caller::new("scan", 1);
        let scope = library("/a");
        let old = take(&mut LeaseRegistry::with_epoch(41), &scope, &scan);
        for epoch in [3, 42] {
            let mut restarted = LeaseRegistry::with_epoch(epoch);
            assert!(restarted.authorize(&scope, old, Some(&scan)).is_err());
            take(&mut restarted, &scope, &scan);
            assert!(restarted.authorize(&scope, old, Some(&scan)).is_err());
        }
        let bases: Vec<u64> = (0..8)
            .map(|_| LeaseRegistry::new().unwrap().last_fence)
            .collect();
        assert!(bases.iter().any(|base| *base != bases[0]), "{bases:?}");
        assert!(bases.iter().all(|base| *base < 1 << 52));
    }

    #[test]
    fn another_module_has_to_wait_for_a_live_lease() {
        let mut table = LeaseRegistry::with_epoch(0);
        let scope = library("/a");
        let (scan, metadata) = (Caller::new("scan", 2), Caller::new("metadata", 9));
        let fence = take(&mut table, &scope, &scan);
        let refused = table.acquire(&scope, &metadata, DEFAULT_TTL_MS);
        assert_eq!(refused.unwrap_err().code, ErrorCode::LeaseHeld);
        table.authorize(&scope, fence, Some(&scan)).unwrap();
        let stolen = table.authorize(&scope, fence, Some(&metadata));
        assert_eq!(stolen.unwrap_err().code, ErrorCode::LeaseNotHeld);
        assert!(table.release(&scope, fence, Some(&metadata)).is_err());

        table.leases.get_mut(&scope).unwrap().expires_at = Instant::now();
        let expired = table.authorize(&scope, fence, Some(&scan));
        assert_eq!(expired.unwrap_err().code, ErrorCode::LeaseExpired);
        assert!(table.renew(&scope, fence, Some(&scan), MIN_TTL_MS).is_err());
        assert!(take(&mut table, &scope, &metadata) > fence);
    }

    #[test]
    fn an_older_generation_waits_for_the_newer_one() {
        let mut table = LeaseRegistry::with_epoch(0);
        let scope = library("/a");
        let (old, new) = (Caller::new("scan", 1), Caller::new("scan", 2));
        let stale = take(&mut table, &scope, &old);
        let fence = take(&mut table, &scope, &new);
        assert_eq!(
            table.authorize(&scope, stale, Some(&old)).unwrap_err().code,
            ErrorCode::StaleFence
        );
        let refused = table.acquire(&scope, &old, DEFAULT_TTL_MS);
        assert_eq!(refused.unwrap_err().code, ErrorCode::LeaseHeld);
        table.release(&scope, fence, Some(&new)).unwrap();
        assert!(take(&mut table, &scope, &old) > fence, "a rollback works");
    }

    #[test]
    fn a_renewal_moves_the_deadline_and_keeps_the_fence() {
        let mut table = LeaseRegistry::with_epoch(0);
        let (scope, scan) = (library("/a"), Caller::new("scan", 1));
        let short = table.acquire(&scope, &scan, MIN_TTL_MS).unwrap();
        let before = table.leases[&scope].clone();
        let until = table
            .renew(&scope, short.fence, Some(&scan), MAX_TTL_MS)
            .unwrap();
        let after = &table.leases[&scope];
        assert_eq!(after.fence, before.fence);
        assert!(until > short.expires_at_ms);
        let moved = after.expires_at - before.expires_at;
        assert!(moved >= Duration::from_millis(MAX_TTL_MS - MIN_TTL_MS));
    }

    #[test]
    fn lifetimes_are_bounded() {
        let mut table = LeaseRegistry::with_epoch(0);
        for ttl in [0, MIN_TTL_MS - 1, MAX_TTL_MS + 1] {
            let refused = table.acquire(&library("/a"), &Caller::new("scan", 1), ttl);
            assert_eq!(refused.unwrap_err().code, ErrorCode::InvalidArguments);
        }
    }
}
