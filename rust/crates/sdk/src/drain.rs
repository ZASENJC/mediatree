//! Drain bookkeeping (03-contracts.md §3.3, 04-hot-swap.md §2 step 6).
//!
//! `POST /internal/drain` puts the generation into `draining` and returns
//! `{"inflight": n, "tasks": [...]}`; the host may call it repeatedly to watch
//! progress, then stops the process at `drain.timeout_ms` (03 §2, `drain`).
//!
//! # Two modes, one registry
//!
//! * `drain.mode = requests` — the host waits for in-flight **requests** to finish.
//!   A long Range read or a transcoded stream may run until the client
//!   disconnects (04 §2 step 6), so the counter must follow the response body, not
//!   the handler's future: [`InflightGuard`] is held by a body wrapper as well.
//! * `drain.mode = tasks` — the module hands over at a checkpoint. In-flight
//!   requests still count, and the module's own [`crate::TaskSummary`] list is what
//!   the host reads to decide whether it may stop early.
//!
//! The registry is a plain struct behind an `Arc`, never a process global: 06 red
//! line 4, and it is what lets two modules (or two generations in a test) coexist
//! in one process.

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::module::{ModuleHandle, TaskSummary};

/// The `{"inflight": n, "tasks": [...]}` body of `POST /internal/drain` (03 §3.3).
///
/// Field order matters for log diffing even though no client parses it, and
/// `tasks` is always present (empty rather than absent) because the host's
/// aggregation reads `.tasks` without a null check.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DrainSnapshot {
    /// Requests currently being served.
    pub inflight: u64,
    /// Long-running tasks the module still owns (03 §6).
    pub tasks: Vec<TaskSummary>,
}

/// Where a generation is in its drain, for `/internal/drain` and `/internal/state`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DrainStatus {
    /// Not draining; new work is accepted.
    Serving,
    /// Draining, `inflight` requests still running.
    Draining {
        /// Requests still being served.
        inflight: u64,
    },
    /// Draining and everything has finished; the host may stop the process.
    Complete {
        /// Always `0`, kept so the shape matches [`DrainStatus::Draining`].
        inflight: u64,
    },
}

impl DrainStatus {
    /// The wire spelling, used as the `status` field of the state summary.
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            DrainStatus::Serving => "serving",
            DrainStatus::Draining { .. } => "draining",
            DrainStatus::Complete { .. } => "drained",
        }
    }

    /// The in-flight count.
    #[must_use]
    pub fn inflight(&self) -> u64 {
        match self {
            DrainStatus::Serving => 0,
            DrainStatus::Draining { inflight } | DrainStatus::Complete { inflight } => *inflight,
        }
    }

    /// Whether every in-flight request has finished.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        matches!(self, DrainStatus::Serving | DrainStatus::Complete { .. })
    }
}

impl fmt::Display for DrainStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} (inflight {})",
            self.as_str(),
            self.inflight()
        )
    }
}

/// Counts in-flight requests and remembers whether drain was requested.
///
/// Cloning shares the counter (`Arc` inside), so the middleware, the body wrapper
/// and the internal endpoints all observe one number.
#[derive(Debug, Clone)]
pub struct DrainRegistry {
    inner: Arc<RegistryInner>,
}

#[derive(Debug)]
struct RegistryInner {
    inflight: AtomicU64,
    /// `0` = not draining, `1` = draining. Also the latch the endpoints read.
    draining: AtomicU64,
    /// Highest in-flight count ever seen, for `/internal/metrics`.
    peak: AtomicU64,
    /// Tasks the module reported at the last drain request.
    last_tasks: Mutex<Vec<TaskSummary>>,
    /// Fires `true` the moment a draining generation reaches zero in-flight
    /// requests, so a watcher can log "handover point reached" without polling.
    ///
    /// It is a *signal*, not an exit condition: 04 §2 step 7 makes the host end the
    /// old process, and 03 §3.3 requires `/internal/drain` to stay queryable, so the
    /// module keeps serving until it is told to stop.
    drained: watch::Sender<bool>,
}

impl Default for DrainRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl DrainRegistry {
    /// A registry that is not draining.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Arc::new(RegistryInner {
                inflight: AtomicU64::new(0),
                draining: AtomicU64::new(0),
                peak: AtomicU64::new(0),
                last_tasks: Mutex::new(Vec::new()),
                drained: watch::channel(false).0,
            }),
        }
    }

    /// Marks the registry as draining and returns whether *this* call was the one
    /// that flipped it.
    ///
    /// The host calls `POST /internal/drain` repeatedly, so the endpoints use the
    /// return value to log "drain started" exactly once.
    #[must_use]
    pub fn begin_drain(&self) -> bool {
        let first = self.inner.draining.swap(1, Ordering::SeqCst) == 0;
        if self.inflight() == 0 {
            // Nothing to wait for: the handover point is already reached.
            self.inner.drained.send_replace(true);
        }
        first
    }

    /// A receiver that becomes `true` once a draining generation has no in-flight
    /// requests left.
    ///
    /// Used by the standalone runner to log the handover point; deliberately *not*
    /// used to stop serving (see [`RegistryInner::drained`]).
    #[must_use]
    pub fn drained_signal(&self) -> watch::Receiver<bool> {
        self.inner.drained.subscribe()
    }

    /// Whether drain was requested.
    #[must_use]
    pub fn is_draining(&self) -> bool {
        self.inner.draining.load(Ordering::SeqCst) == 1
    }

    /// Current in-flight request count.
    #[must_use]
    pub fn inflight(&self) -> u64 {
        self.inner.inflight.load(Ordering::SeqCst)
    }

    /// Peak in-flight count since start.
    #[must_use]
    pub fn peak(&self) -> u64 {
        self.inner.peak.load(Ordering::SeqCst)
    }

    /// The status, combining the drain latch with the live count.
    #[must_use]
    pub fn status(&self) -> DrainStatus {
        let inflight = self.inflight();
        if !self.is_draining() {
            return DrainStatus::Serving;
        }
        if inflight == 0 {
            DrainStatus::Complete { inflight }
        } else {
            DrainStatus::Draining { inflight }
        }
    }

    /// Records a request entering the handler.
    ///
    /// Returns a guard that decrements on drop, so a panicking handler, an early
    /// return and a completed response all release the slot. The guard is what the
    /// streaming path must keep alive for the life of the body (04 §2 step 6).
    #[must_use]
    pub fn enter(&self) -> InflightGuard {
        let now = self.inner.inflight.fetch_add(1, Ordering::SeqCst) + 1;
        self.inner.peak.fetch_max(now, Ordering::SeqCst);
        InflightGuard {
            registry: self.clone(),
        }
    }

    /// Snapshots the body `POST /internal/drain` returns, and adopts `tasks`.
    ///
    /// The snapshot carries whatever the module last reported; [`Self::remember_tasks`]
    /// is how the internal endpoint replaces it, so a module does not have to be
    /// consulted twice in one call.
    #[must_use]
    pub fn snapshot(&self) -> DrainSnapshot {
        DrainSnapshot {
            inflight: self.inflight(),
            tasks: self.lock_tasks().clone(),
        }
    }

    /// Replaces the task list reported by the next drain snapshot.
    pub fn remember_tasks(&self, tasks: Vec<TaskSummary>) {
        *self.lock_tasks() = tasks;
    }

    fn lock_tasks(&self) -> MutexGuard<'_, Vec<TaskSummary>> {
        self.inner
            .last_tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Holds one in-flight slot for as long as it lives.
///
/// Not `Clone` on purpose: cloning would let a second holder outlive the first and
/// make the count drift.
#[derive(Debug)]
pub struct InflightGuard {
    registry: DrainRegistry,
}

impl InflightGuard {
    /// Drops the slot early, e.g. when a handler returns a body it no longer tracks.
    pub fn release(self) {
        drop(self);
    }
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        let remaining = self
            .registry
            .inner
            .inflight
            .fetch_sub(1, Ordering::SeqCst)
            .saturating_sub(1);
        if remaining == 0 && self.registry.is_draining() {
            self.registry.inner.drained.send_replace(true);
        }
    }
}

/// Runs one request body to completion while holding an in-flight slot.
///
/// The guard lives in the wrapper's state, so it is released when the body is
/// dropped — which for a streaming response is when the client disconnects (04 §2
/// step 6: "长 Range 读取、转码流可以持续到客户端断开").
#[derive(Debug)]
pub struct TrackedBody {
    /// The inner body.
    pub inner: axum::body::Body,
    /// The slot. Field order matters: the guard drops after the body.
    pub guard: InflightGuard,
}

impl TrackedBody {
    /// Wraps `body`, taking another in-flight slot.
    ///
    /// Used when the response outlives the handler's own guard (the streaming
    /// case). A non-streaming handler simply keeps its single slot.
    #[must_use]
    pub fn wrap(registry: &DrainRegistry, body: axum::body::Body) -> Self {
        Self {
            inner: body,
            guard: registry.enter(),
        }
    }
}

/// The set of drain-related facts `/internal/state` reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DrainReport {
    /// `serving` / `draining` / `drained`.
    pub status: String,
    /// Requests currently being served.
    pub inflight: u64,
}

impl DrainReport {
    /// Builds the report from a registry and a module handle.
    ///
    /// The handle is consulted so a module that the host stopped without draining
    /// (a `SIGTERM`) reports `stopped` rather than `serving`.
    #[must_use]
    pub fn read(registry: &DrainRegistry, handle: &ModuleHandle) -> Self {
        let status = match handle.phase() {
            crate::module::ModulePhase::Stopped => "stopped",
            _ => registry.status().as_str(),
        };
        Self {
            status: status.to_string(),
            inflight: registry.inflight(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counting_is_symmetric_and_peaked() {
        let registry = DrainRegistry::new();
        assert_eq!(registry.status(), DrainStatus::Serving);
        assert_eq!(registry.inflight(), 0);

        let first = registry.enter();
        let second = registry.enter();
        assert_eq!(registry.inflight(), 2);
        assert_eq!(registry.peak(), 2);
        drop(first);
        assert_eq!(registry.inflight(), 1);
        assert_eq!(registry.peak(), 2, "peak does not decrease");
        // `release` is the explicit spelling of `drop`.
        second.release();
        assert_eq!(registry.inflight(), 0);
    }

    #[test]
    fn drain_flips_once_and_reaches_complete_at_zero() {
        let registry = DrainRegistry::new();
        let guard = registry.enter();
        assert!(registry.begin_drain(), "first call flips the latch");
        assert!(!registry.begin_drain(), "repeated calls report false");
        assert!(registry.is_draining());
        assert_eq!(
            registry.status(),
            DrainStatus::Draining { inflight: 1 },
            "an in-flight request keeps the generation alive"
        );
        let snapshot = registry.snapshot();
        assert_eq!(snapshot.inflight, 1);
        assert!(snapshot.tasks.is_empty());

        drop(guard);
        assert_eq!(registry.status(), DrainStatus::Complete { inflight: 0 });
        assert!(registry.status().is_complete());
        assert_eq!(registry.status().as_str(), "drained");
    }

    #[test]
    fn tasks_are_remembered_verbatim() {
        let registry = DrainRegistry::new();
        registry.remember_tasks(vec![TaskSummary::new("01J", "scan", "running")
            .with_checkpoint(serde_json::json!({"cursor": 7}))]);
        let snapshot = registry.snapshot();
        assert_eq!(snapshot.tasks.len(), 1);
        assert_eq!(snapshot.tasks[0].id, "01J");
        assert_eq!(
            snapshot.tasks[0].checkpoint,
            Some(serde_json::json!({"cursor": 7}))
        );
        // The wire shape is exactly 03 §3.3's `{"inflight": n, "tasks": [...]}`.
        let json = serde_json::to_string(&snapshot).expect("serialisable");
        assert!(json.starts_with(r#"{"inflight":0,"tasks":[{"#), "{json}");
    }

    #[tokio::test]
    async fn the_drained_signal_fires_once_the_last_request_leaves() {
        let registry = DrainRegistry::new();
        let mut signal = registry.drained_signal();
        assert!(!*signal.borrow());

        let guard = registry.enter();
        assert!(registry.begin_drain());
        assert!(!*signal.borrow(), "one request is still in flight");
        drop(guard);
        // `send_replace` wakes the receiver; `borrow` is already the new value.
        assert!(*signal.borrow());
        signal.changed().await.expect("the sender is alive");
        assert!(*signal.borrow());

        // Draining with nothing in flight fires immediately.
        let registry = DrainRegistry::new();
        let signal = registry.drained_signal();
        assert!(registry.begin_drain());
        assert!(*signal.borrow());
    }

    #[test]
    fn a_clone_shares_the_counter() {
        let registry = DrainRegistry::new();
        let observer = registry.clone();
        let guard = registry.enter();
        assert_eq!(observer.inflight(), 1);
        drop(guard);
        assert_eq!(observer.inflight(), 0);
    }

    #[tokio::test]
    async fn a_tracked_body_holds_its_slot_until_dropped() {
        let registry = DrainRegistry::new();
        let body = TrackedBody::wrap(&registry, axum::body::Body::from("hello"));
        assert_eq!(registry.inflight(), 1);
        assert_eq!(body.guard.registry.inflight(), 1);
        drop(body);
        assert_eq!(registry.inflight(), 0);
    }

    #[test]
    fn report_reflects_the_lifecycle_phase() {
        let registry = DrainRegistry::new();
        let handle = ModuleHandle::new("demo");
        let report = DrainReport::read(&registry, &handle);
        assert_eq!(report.status, "serving");
        let _ = registry.begin_drain();
        assert_eq!(DrainReport::read(&registry, &handle).status, "drained");
        handle.mark_stopped();
        assert_eq!(
            DrainReport::read(&registry, &handle).status,
            "stopped",
            "a SIGTERM without drain must not look like a healthy generation"
        );
    }

    #[test]
    fn status_display_carries_the_count() {
        assert_eq!(
            DrainStatus::Draining { inflight: 3 }.to_string(),
            "draining (inflight 3)"
        );
        assert_eq!(DrainStatus::Serving.inflight(), 0);
    }
}
