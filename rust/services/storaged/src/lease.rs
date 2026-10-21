//! Leases and fences (03-contracts.md §4.1), implemented.
//!
//! # The invariant that makes fencing work
//!
//! For every scope, storaged keeps a **monotonically increasing fence** and at
//! most one live holder. The fence only ever goes up:
//!
//! ```text
//! gen1 acquires            fence 1, holder gen1
//! gen1 hangs
//! lease expires            (or gen2 force-acquires)
//! gen2 acquires            fence 2, holder gen2
//! gen1 wakes, writes       supplies 1  ->  1 < 2  ->  409 stale_fence
//! ```
//!
//! Two design points carry the weight:
//!
//! 1. **The fence survives release and expiry.** `lease.release` clears the
//!    holder but keeps the counter; otherwise gen1's `1` would become current
//!    again when gen2 acquired.
//! 2. **The check is `supplied < current`, on every scoped command, inside the
//!    same mutex that guards the write.** A check that runs before the write lock
//!    is taken is a TOCTOU bug: two writers could both pass the check and then
//!    both write. [`LeaseRegistry::authorize`] is therefore called while the
//!    caller holds the write guard (see `Service::write`).
//!
//! # Why expire instead of wait
//!
//! A crashed generation never calls `lease.release`. Without expiry, one `kill -9`
//! during a scan would wedge the library forever. Expiry is therefore the liveness
//! mechanism and fencing is the safety mechanism; they are separate and both are
//! required. The TTL defaults to [`DEFAULT_TTL_MS`] and a holder renews at half of
//! it, which tolerates one missed renewal.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use storage_api::{ErrorCode, Fence, LeaseGrant, Scope, StoragedError};

/// Default lease TTL: 60 seconds.
///
/// Chosen against the scan module's real cadence: `scan.upsert_movies` batches are
/// seconds apart even on a cold library, and a full rescan of a large library can
/// take minutes, so the holder must renew. 60 s tolerates one missed renewal at a
/// 30 s renewal interval without a spurious takeover.
pub const DEFAULT_TTL_MS: u64 = 60_000;

/// The shortest TTL a client may request.
///
/// Below one second, renewal latency starts to matter more than the write
/// duration, and a lease that expires mid-transaction would abort a legitimate
/// writer. Storaged rejects shorter requests rather than clamping, so a client
/// cannot believe it has more time than it does.
pub const MIN_TTL_MS: u64 = 1_000;

/// The longest TTL a client may request.
///
/// Ten minutes: long enough for any single batch, short enough that a crashed
/// generation is recovered from in bounded time. A longer lease is rejected for
/// the same reason as a shorter one — the caller must not be wrong about its
/// own liveness budget.
pub const MAX_TTL_MS: u64 = 10 * 60_000;

/// One scope's lease state.
#[derive(Debug, Clone)]
struct ScopeLease {
    /// The most recently granted fence, or `None` before the first acquire.
    ///
    /// `Option` rather than a `Fence` defaulted to zero: "never granted" and
    /// "granted fence zero" must not be representable as the same state, because
    /// the first real grant is [`Fence::FIRST`].
    last_fence: Option<Fence>,
    /// The live holder, if any. `None` after a release or an expiry.
    holder: Option<Holder>,
}

#[derive(Debug, Clone)]
struct Holder {
    /// `<module>@<gen>` (03 §4.1).
    identity: String,
    /// When the lease stops being valid.
    expires_at: Instant,
}

/// The result of an acquire.
#[derive(Debug, Clone)]
pub struct Acquired {
    /// The grant to return to the caller.
    pub grant: LeaseGrant,
    /// Whether an expired holder was replaced.
    pub took_over: bool,
}

/// All leases, keyed by scope.
///
/// Held inside an `Arc<Mutex<…>>` by [`crate::Service`]. `Mutex`, not `RwLock`:
/// every operation mutates (acquire bumps the fence, renew pushes the deadline,
/// release clears the holder), and `authorize` needs to be able to expire a lease
/// lazily, so there is no read-only fast path worth the extra lock machinery.
///
/// Red line 4 (no process-global mutable state) is respected: the registry is a
/// field of the service struct, not a `static`. Per red line 4's own wording, a
/// "pure cache" may live in the module struct because losing it on restart is
/// harmless — and that is exactly what leases are here: a restart kills every
/// writer it could have been fencing, so the counters start from zero with no
/// stale writer left alive. (A restarted storaged and a surviving module is
/// impossible: the host restarts storaged only after stopping its clients, and
/// `06-collaboration.md` red line 10 keeps generation handover in the host.)
#[derive(Debug, Default)]
pub struct LeaseRegistry {
    scopes: BTreeMap<String, ScopeLease>,
}

/// A shared, thread-safe lease registry.
pub type SharedLeases = Arc<Mutex<LeaseRegistry>>;

impl LeaseRegistry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Wraps the registry in the `Arc<Mutex<…>>` the service holds.
    #[must_use]
    pub fn shared() -> SharedLeases {
        Arc::new(Mutex::new(LeaseRegistry::new()))
    }

    /// Acquires a lease, superseding any expired holder.
    ///
    /// The new fence is `previous + 1` regardless of whether the previous holder
    /// was alive: a live holder is a conflict, not something to wait for, because
    /// the host only starts a new generation after the old one stopped. Returning
    /// an error instead would make a hot-swap deadlock on a lease whose holder is
    /// gone but whose TTL has not elapsed.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::InvalidArguments`] for a TTL outside
    /// `MIN_TTL_MS..=MAX_TTL_MS`, [`ErrorCode::InvalidScope`] for a bad scope,
    /// [`ErrorCode::MaintenanceInProgress`] when a non-maintenance scope is
    /// acquired while the maintenance lease is live.
    pub fn acquire(
        &mut self,
        scope: &Scope,
        holder: &str,
        ttl_ms: u64,
    ) -> Result<Acquired, StoragedError> {
        let ttl = validate_ttl(ttl_ms)?;
        if holder.is_empty() || holder.chars().any(char::is_control) {
            return Err(StoragedError::new(
                ErrorCode::InvalidArguments,
                "holder must be a non-empty `<module>@<gen>` string",
            ));
        }
        let now = Instant::now();

        // The maintenance window vetoes every other scope (DIFF-007: a restore
        // must stop all writers, not just one library's).
        if !scope.is_maintenance() {
            if let Some(maintenance) = self.scopes.get(crate::MAINTENANCE_SCOPE) {
                if maintenance.is_live(now) {
                    return Err(StoragedError::new(
                        ErrorCode::MaintenanceInProgress,
                        format!(
                            "cannot take lease `{scope}` while `{}` holds the maintenance lease",
                            maintenance.holder_identity()
                        ),
                    )
                    .with_hint("retry after the snapshot or restore finishes"));
                }
            }
        }

        let took_over = self
            .scopes
            .get(scope.as_str())
            .map(|lease| lease.holder.is_some() && !lease.is_live(now))
            .unwrap_or(false);

        let entry = self
            .scopes
            .entry(scope.as_str().to_owned())
            .or_insert(ScopeLease {
                last_fence: None,
                holder: None,
            });
        // First acquire on a fresh scope hands out `FIRST`; every later one bumps,
        // including after a release or an expiry.
        let fence = entry.last_fence.map_or(Fence::FIRST, Fence::next);
        entry.last_fence = Some(fence);
        entry.holder = Some(Holder {
            identity: holder.to_owned(),
            expires_at: now + ttl,
        });

        Ok(Acquired {
            grant: LeaseGrant {
                scope: scope.as_str().to_owned(),
                fence,
                expires_at_ms: unix_millis() + ttl_ms,
                took_over,
            },
            took_over,
        })
    }

    /// Extends a lease. The fence does not change — renewing is not re-acquiring.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::LeaseNotHeld`] when no holder exists,
    /// [`ErrorCode::LeaseExpired`] when the holder's TTL lapsed (the caller must
    /// acquire again, and will get a new fence), [`ErrorCode::StaleFence`] when
    /// the fence is older than the scope's.
    pub fn renew(
        &mut self,
        scope: &Scope,
        fence: Fence,
        ttl_ms: u64,
    ) -> Result<u64, StoragedError> {
        let ttl = validate_ttl(ttl_ms)?;
        let now = Instant::now();
        let entry = self.scopes.get_mut(scope.as_str()).ok_or_else(|| {
            StoragedError::new(
                ErrorCode::LeaseNotHeld,
                format!("no lease has ever been taken for scope `{scope}`"),
            )
        })?;
        check_fence(scope, entry.last_fence, fence)?;
        let holder = entry.holder.as_mut().ok_or_else(|| {
            StoragedError::new(
                ErrorCode::LeaseNotHeld,
                format!("scope `{scope}` has no live holder"),
            )
        })?;
        if holder.expires_at <= now {
            return Err(StoragedError::new(
                ErrorCode::LeaseExpired,
                format!("lease `{scope}` expired before it was renewed"),
            )
            .with_hint("acquire a new lease; the fence will increase"));
        }
        holder.expires_at = now + ttl;
        Ok(unix_millis() + ttl_ms)
    }

    /// Releases a lease.
    ///
    /// The fence is kept. See the module docs: resetting it would make a stale
    /// writer's number current again.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::StaleFence`] for an old fence, [`ErrorCode::LeaseNotHeld`]
    /// when the scope has no holder.
    pub fn release(&mut self, scope: &Scope, fence: Fence) -> Result<(), StoragedError> {
        let entry = self.scopes.get_mut(scope.as_str()).ok_or_else(|| {
            StoragedError::new(
                ErrorCode::LeaseNotHeld,
                format!("no lease has ever been taken for scope `{scope}`"),
            )
        })?;
        check_fence(scope, entry.last_fence, fence)?;
        if entry.holder.take().is_none() {
            return Err(StoragedError::new(
                ErrorCode::LeaseNotHeld,
                format!("scope `{scope}` has no live holder to release"),
            ));
        }
        Ok(())
    }

    /// Authorizes one scoped write: the fence must be current *and* its holder
    /// must still be live, and no maintenance lease may block it.
    ///
    /// This is the single gate every fenced command goes through. It is called
    /// while the caller holds the write guard, so "check passed" and "write
    /// happened" cannot be interleaved by another writer.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::LeaseNotHeld`], [`ErrorCode::LeaseExpired`],
    /// [`ErrorCode::StaleFence`] or [`ErrorCode::MaintenanceInProgress`].
    pub fn authorize(&mut self, scope: &Scope, fence: Fence) -> Result<(), StoragedError> {
        let now = Instant::now();

        if !scope.is_maintenance() {
            if let Some(maintenance) = self.scopes.get(crate::MAINTENANCE_SCOPE) {
                if maintenance.is_live(now) {
                    return Err(StoragedError::new(
                        ErrorCode::MaintenanceInProgress,
                        format!(
                            "`{}` holds the maintenance lease; every write is paused (DIFF-007)",
                            maintenance.holder_identity()
                        ),
                    )
                    .with_hint("retry after the snapshot or restore finishes"));
                }
            }
        }

        let entry = self.scopes.get_mut(scope.as_str()).ok_or_else(|| {
            StoragedError::new(
                ErrorCode::LeaseNotHeld,
                format!("scope `{scope}` has no lease; acquire one before writing"),
            )
        })?;
        check_fence(scope, entry.last_fence, fence)?;
        let holder = entry.holder.as_ref().ok_or_else(|| {
            StoragedError::new(
                ErrorCode::LeaseNotHeld,
                format!("scope `{scope}` was released; acquire a new lease"),
            )
        })?;
        if holder.expires_at <= now {
            return Err(StoragedError::new(
                ErrorCode::LeaseExpired,
                format!(
                    "lease `{scope}` held by `{}` expired; acquire a new one",
                    holder.identity
                ),
            ));
        }
        Ok(())
    }

    /// The current (most recently granted) fence for a scope.
    #[must_use]
    pub fn current_fence(&self, scope: &Scope) -> Option<Fence> {
        self.scopes
            .get(scope.as_str())
            .and_then(|lease| lease.last_fence)
    }

    /// The live holder identity for a scope, for diagnostics and tests.
    #[must_use]
    pub fn live_holder(&self, scope: &Scope) -> Option<&str> {
        let now = Instant::now();
        self.scopes
            .get(scope.as_str())
            .filter(|lease| lease.is_live(now))
            .and_then(|lease| lease.holder.as_ref().map(|holder| holder.identity.as_str()))
    }

    /// How many scopes the registry knows about.
    #[must_use]
    pub fn scope_count(&self) -> usize {
        self.scopes.len()
    }
}

impl ScopeLease {
    fn is_live(&self, now: Instant) -> bool {
        self.holder
            .as_ref()
            .map(|holder| holder.expires_at > now)
            .unwrap_or(false)
    }

    fn holder_identity(&self) -> &str {
        self.holder
            .as_ref()
            .map(|holder| holder.identity.as_str())
            .unwrap_or("<none>")
    }
}

fn check_fence(
    scope: &Scope,
    current: Option<Fence>,
    supplied: Fence,
) -> Result<(), StoragedError> {
    let Some(current) = current else {
        return Err(StoragedError::new(
            ErrorCode::LeaseNotHeld,
            format!("scope `{scope}` has never granted a fence; acquire a lease first"),
        ));
    };
    if supplied < current {
        return Err(StoragedError::stale_fence(
            scope.as_str(),
            supplied.value(),
            current.value(),
        ));
    }
    if supplied > current {
        // A *future* fence is not a stale writer, so it is a different error:
        // it means the caller is confused about which scope or generation it is,
        // and silently accepting it would let a writer skip a takeover.
        return Err(StoragedError::new(
            ErrorCode::LeaseNotHeld,
            format!(
                "scope `{scope}` has fence {}, but the request supplied {}; this fence was never granted",
                current.value(),
                supplied.value()
            ),
        ));
    }
    Ok(())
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
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> Scope {
        Scope::library("/media/anime").expect("scope")
    }

    #[test]
    fn first_acquire_hands_out_fence_one() {
        let mut registry = LeaseRegistry::new();
        let acquired = registry
            .acquire(&scope(), "scan@1", DEFAULT_TTL_MS)
            .expect("acquire");
        assert_eq!(acquired.grant.fence, Fence::FIRST);
        assert!(!acquired.took_over);
    }

    #[test]
    fn a_second_acquire_bumps_the_fence_even_after_release() {
        let mut registry = LeaseRegistry::new();
        let first = registry
            .acquire(&scope(), "scan@1", DEFAULT_TTL_MS)
            .expect("acquire");
        registry
            .release(&scope(), first.grant.fence)
            .expect("release");
        let second = registry
            .acquire(&scope(), "scan@2", DEFAULT_TTL_MS)
            .expect("acquire");
        assert_eq!(second.grant.fence.value(), first.grant.fence.value() + 1);
        // The whole point: the released generation's fence is now stale.
        let error = registry
            .authorize(&scope(), first.grant.fence)
            .expect_err("stale");
        assert_eq!(error.code, ErrorCode::StaleFence);
        assert_eq!(error.status(), 409);
    }

    #[test]
    fn release_keeps_the_fence_so_a_woken_writer_is_rejected() {
        let mut registry = LeaseRegistry::new();
        let first = registry
            .acquire(&scope(), "scan@1", DEFAULT_TTL_MS)
            .expect("acquire");
        registry
            .release(&scope(), first.grant.fence)
            .expect("release");
        // Even with no holder at all, the old fence must not authorize a write.
        let error = registry
            .authorize(&scope(), first.grant.fence)
            .expect_err("released");
        assert!(matches!(
            error.code,
            ErrorCode::LeaseNotHeld | ErrorCode::StaleFence
        ));
    }

    #[test]
    fn a_live_holder_can_write_with_its_fence() {
        let mut registry = LeaseRegistry::new();
        let acquired = registry
            .acquire(&scope(), "scan@1", DEFAULT_TTL_MS)
            .expect("acquire");
        registry
            .authorize(&scope(), acquired.grant.fence)
            .expect("authorized");
    }

    #[test]
    fn renew_extends_without_changing_the_fence() {
        let mut registry = LeaseRegistry::new();
        let acquired = registry
            .acquire(&scope(), "scan@1", MIN_TTL_MS)
            .expect("acquire");
        let expires = registry
            .renew(&scope(), acquired.grant.fence, MAX_TTL_MS)
            .expect("renew");
        assert!(expires > 0);
        assert_eq!(registry.current_fence(&scope()), Some(acquired.grant.fence));
    }

    #[test]
    fn ttl_bounds_are_enforced() {
        let mut registry = LeaseRegistry::new();
        for ttl in [0, MIN_TTL_MS - 1, MAX_TTL_MS + 1] {
            let error = registry
                .acquire(&scope(), "scan@1", ttl)
                .expect_err("rejected");
            assert_eq!(error.code, ErrorCode::InvalidArguments, "ttl={ttl}");
        }
    }

    #[test]
    fn a_future_fence_is_rejected_as_never_granted() {
        let mut registry = LeaseRegistry::new();
        let acquired = registry
            .acquire(&scope(), "scan@1", DEFAULT_TTL_MS)
            .expect("acquire");
        let error = registry
            .authorize(&scope(), Fence::new(acquired.grant.fence.value() + 5))
            .expect_err("future");
        assert_eq!(error.code, ErrorCode::LeaseNotHeld);
        assert!(error.message.contains("never granted"));
    }

    #[test]
    fn maintenance_lease_blocks_every_other_scope() {
        let mut registry = LeaseRegistry::new();
        let maintenance = Scope::maintenance();
        let held = registry
            .acquire(&maintenance, "backup@9", DEFAULT_TTL_MS)
            .expect("acquire");
        let error = registry
            .acquire(&scope(), "scan@1", DEFAULT_TTL_MS)
            .expect_err("blocked");
        assert_eq!(error.code, ErrorCode::MaintenanceInProgress);
        registry
            .release(&maintenance, held.grant.fence)
            .expect("release");
        registry
            .acquire(&scope(), "scan@1", DEFAULT_TTL_MS)
            .expect("acquire after release");
    }

    #[test]
    fn maintenance_lease_pauses_writes_that_already_hold_a_lease() {
        let mut registry = LeaseRegistry::new();
        let writer = registry
            .acquire(&scope(), "scan@1", DEFAULT_TTL_MS)
            .expect("acquire");
        let maintenance = Scope::maintenance();
        registry
            .acquire(&maintenance, "backup@9", DEFAULT_TTL_MS)
            .expect("acquire maintenance");
        let error = registry
            .authorize(&scope(), writer.grant.fence)
            .expect_err("paused");
        assert_eq!(error.code, ErrorCode::MaintenanceInProgress);
    }

    #[test]
    fn expired_lease_is_reported_as_expired_not_stale() {
        let mut registry = LeaseRegistry::new();
        let acquired = registry
            .acquire(&scope(), "scan@1", MIN_TTL_MS)
            .expect("acquire");
        // Rewind the deadline directly: sleeping a second per test is worse than
        // reaching into the private field from the module's own test.
        registry
            .scopes
            .get_mut(scope().as_str())
            .expect("entry")
            .holder
            .as_mut()
            .expect("holder")
            .expires_at = Instant::now() - Duration::from_millis(1);
        let error = registry
            .authorize(&scope(), acquired.grant.fence)
            .expect_err("expired");
        assert_eq!(error.code, ErrorCode::LeaseExpired);
    }

    #[test]
    fn takeover_of_an_expired_holder_is_recorded() {
        let mut registry = LeaseRegistry::new();
        registry
            .acquire(&scope(), "scan@1", MIN_TTL_MS)
            .expect("acquire");
        registry
            .scopes
            .get_mut(scope().as_str())
            .expect("entry")
            .holder
            .as_mut()
            .expect("holder")
            .expires_at = Instant::now() - Duration::from_millis(1);
        let taken = registry
            .acquire(&scope(), "scan@2", DEFAULT_TTL_MS)
            .expect("acquire");
        assert!(taken.took_over);
    }

    #[test]
    fn empty_holder_is_rejected() {
        let mut registry = LeaseRegistry::new();
        let error = registry
            .acquire(&scope(), "", DEFAULT_TTL_MS)
            .expect_err("rejected");
        assert_eq!(error.code, ErrorCode::InvalidArguments);
    }
}
