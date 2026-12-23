//! 在途请求计数与排空状态。

use std::fmt;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};

use hyper::body::{Frame, SizeHint};
use serde::{Deserialize, Serialize};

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
        self.inner.draining.swap(1, Ordering::SeqCst) == 0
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
        self.registry.inner.inflight.fetch_sub(1, Ordering::SeqCst);
    }
}

/// 响应体，发送完或被丢弃之前一直占用一个在途名额。
#[derive(Debug)]
pub(crate) struct TrackedBody {
    inner: axum::body::Body,
    _guard: InflightGuard,
}

impl TrackedBody {
    pub(crate) fn new(inner: axum::body::Body, guard: InflightGuard) -> Self {
        Self {
            inner,
            _guard: guard,
        }
    }
}

impl hyper::body::Body for TrackedBody {
    type Data = axum::body::Bytes;
    type Error = axum::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        Pin::new(&mut self.get_mut().inner).poll_frame(context)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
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

        drop(guard);
        assert_eq!(registry.status(), DrainStatus::Complete { inflight: 0 });
        assert!(registry.status().is_complete());
        assert_eq!(registry.status().as_str(), "drained");
    }

    #[test]
    fn the_snapshot_has_the_contract_shape() {
        let snapshot = DrainSnapshot {
            inflight: 0,
            tasks: vec![TaskSummary::new("01J", "scan", "running")
                .with_checkpoint(serde_json::json!({"cursor": 7}))],
        };
        assert_eq!(
            serde_json::to_string(&snapshot).expect("serialisable"),
            r#"{"inflight":0,"tasks":[{"id":"01J","kind":"scan","state":"running","checkpoint":{"cursor":7}}]}"#
        );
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
        let body = TrackedBody::new(axum::body::Body::from("hello"), registry.enter());
        assert_eq!(registry.inflight(), 1);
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
