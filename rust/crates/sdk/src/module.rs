//! The `Module` trait: what a business module implements, and what it may assume.
//!
//! # The shape of the contract
//!
//! A module supplies exactly three things — a manifest, its routes and its
//! readiness — and may additionally describe the state it wants to hand to its
//! successor. Everything else (transport, internal token, `X-MT-Auth`, drain
//! bookkeeping, metrics, logs) belongs to the SDK. This is the split 03 §3.2 asks
//! for: "模块只实现业务逻辑，**不做鉴权**".
//!
//! ```
//! use std::sync::Arc;
//! use sdk::{Module, ModuleManifest, ModuleRoutes};
//!
//! struct Hello { manifest: ModuleManifest }
//!
//! impl Module for Hello {
//!     fn manifest(&self) -> &ModuleManifest { &self.manifest }
//!
//!     fn routes(self: Arc<Self>) -> ModuleRoutes {
//!         ModuleRoutes::new()
//!     }
//! }
//! # let _ = Hello { manifest: sdk::demo::example_manifest() };
//! ```
//!
//! # `routes(self: Arc<Self>)`, and why not `&self`
//!
//! Handlers outlive the call that builds the router: each one captures whatever it
//! needs to do its work, and a module's state is behind the `Arc` the SDK already
//! owns. An `Arc<Self>` receiver lets a module clone that handle into every closure
//! without a second layer of interior mutability, and without the module having to
//! keep a `Weak<Self>` field of its own type. It also keeps the trait honest about
//! lifetimes: nothing borrowed from `self` can escape into a route.
//!
//! The trait is therefore **not object safe** and is not meant to be: the host
//! builds each module concretely ([`crate::Sdk::new`] is generic over `M`), so a
//! `dyn Module` would buy nothing and cost the `Arc<Self>` receiver.
//!
//! # Where business state lives
//!
//! In the module's own fields (06 red line 4). This crate declares no `static mut`
//! and no `Lazy<Mutex<…>>`; a cache in a module struct is fine because a restart
//! losing it is fine. Anything that must survive a restart goes through the host
//! tasks API (03 §6, C6) — which is also why [`Module::state_summary`] returns an
//! *opaque* checkpoint rather than making the SDK interpret it: the format belongs
//! to the module and is versioned by the manifest's `state_version` (03 §2).

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::config::ConfigSnapshot;
use crate::routes::ModuleRoutes;
use crate::ModuleManifest;

/// How far a module got with its own start-up.
///
/// 03 §3.3 defines `/internal/ready` as "数据库已打开、必需依赖已解析、启动时的自检
/// 通过后返回 200". That is the *module's* knowledge, so the module reports it; the
/// SDK only combines it with the lifecycle phase ([`ModulePhase`]) that the host
/// drives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Readiness {
    /// Ready to serve.
    Ready,
    /// Still starting: dependencies unresolved, database not opened, self-check
    /// running. `/internal/ready` answers 503.
    Starting {
        /// Operator-facing reason, logged and returned in the 503 body.
        reason: String,
    },
    /// Started but unhealthy: a dependency it needs is gone. `/internal/ready`
    /// answers 503, which makes the host mark the module `degraded` after three
    /// failures (04 §1) and the gateway stop routing to it.
    Degraded {
        /// Operator-facing reason.
        reason: String,
    },
}

impl Readiness {
    /// Whether this counts as ready.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        matches!(self, Readiness::Ready)
    }

    /// The reason text, when not ready.
    #[must_use]
    pub fn reason(&self) -> &str {
        match self {
            Readiness::Ready => "",
            Readiness::Starting { reason } | Readiness::Degraded { reason } => reason,
        }
    }
}

/// The lifecycle phase of one module process (04 §1, module side).
///
/// ```text
/// starting ──ready──▶ ready ──drain──▶ draining ──stop──▶ stopped
///     │                  │  ▲
///     └────degraded◀─────┘  └──degraded recovers──
/// ```
///
/// The host owns the *other* half of the state machine (crashloop, backoff,
/// disabled); a process cannot observe its own crash, so [`ModulePhase`] stops at
/// `stopped`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModulePhase {
    /// Process is up, self-check not finished.
    Starting,
    /// Serving.
    Ready,
    /// Serving, but `/internal/ready` is failing.
    Degraded,
    /// `POST /internal/drain` was called: in-flight work continues, the host may
    /// stop this process at `drain.timeout_ms` (04 §2 step 6).
    Draining,
    /// Graceful shutdown is under way.
    Stopped,
}

impl ModulePhase {
    /// The wire spelling, identical to the serde output and to
    /// `GET /api/modules[].state` (03 §7).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            ModulePhase::Starting => "starting",
            ModulePhase::Ready => "ready",
            ModulePhase::Degraded => "degraded",
            ModulePhase::Draining => "draining",
            ModulePhase::Stopped => "stopped",
        }
    }

    /// Whether new work may start in this phase.
    #[must_use]
    pub fn accepts_new_work(self) -> bool {
        matches!(self, ModulePhase::Ready | ModulePhase::Degraded)
    }
}

impl fmt::Display for ModulePhase {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// One long-running task the module wants the host to see (03 §6).
///
/// The SDK carries it verbatim: `id`/`kind`/`state` are the task contract's fields
/// and `checkpoint` is the module's opaque JSON, constrained only by the
/// manifest's `state_version` (03 §2). C6 owns the full registry; this type is the
/// module-side projection `/internal/drain` and `/internal/state` report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSummary {
    /// Task id, stable across generations.
    pub id: String,
    /// `scan` / `scrape` / `backup` / `restore` / `update` / `plugin-install` (03 §6).
    pub kind: String,
    /// `queued` / `running` / `cancelling` / `cancelled` / `done` / `failed` /
    /// `interrupted` (03 §6).
    pub state: String,
    /// Opaque checkpoint the next generation resumes from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<serde_json::Value>,
}

impl TaskSummary {
    /// Builds a summary; `checkpoint` starts empty.
    #[must_use]
    pub fn new(id: impl Into<String>, kind: impl Into<String>, state: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            kind: kind.into(),
            state: state.into(),
            checkpoint: None,
        }
    }

    /// Attaches the checkpoint, for a `mode: tasks` drain (04 §2 step 6).
    #[must_use]
    pub fn with_checkpoint(mut self, checkpoint: serde_json::Value) -> Self {
        self.checkpoint = Some(checkpoint);
        self
    }
}

/// What `/internal/state` may hand to the next generation (03 §3.3).
///
/// Deliberately opaque: the SDK does not interpret the checkpoint, it only
/// transports it. A module with nothing to hand over returns
/// [`StateSummary::default`], which serialises to `{"checkpoint":null}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateSummary {
    /// The module's own checkpoint, in whatever shape it chose.
    #[serde(default)]
    pub checkpoint: Option<serde_json::Value>,
}

impl StateSummary {
    /// A summary carrying `checkpoint`.
    #[must_use]
    pub fn with_checkpoint(checkpoint: serde_json::Value) -> Self {
        Self {
            checkpoint: Some(checkpoint),
        }
    }
}

/// The SDK half of one module's lifecycle: phase, readiness and shutdown.
///
/// Cheap to clone (an `Arc` inside), which is how the router, the internal
/// endpoints and the runner all observe the same module without a process global
/// (06 red line 4).
#[derive(Debug, Clone)]
pub struct ModuleHandle {
    inner: Arc<HandleInner>,
}

#[derive(Debug)]
struct HandleInner {
    module_id: String,
    phase: Mutex<ModulePhase>,
    /// Why the module is degraded, if it is.
    degraded_reason: Mutex<Option<String>>,
    ready_at_ms: AtomicU64,
    shutdown: watch::Sender<bool>,
}

impl ModuleHandle {
    /// A handle in [`ModulePhase::Starting`].
    #[must_use]
    pub fn new(module_id: impl Into<String>) -> Self {
        let (shutdown, _) = watch::channel(false);
        Self {
            inner: Arc::new(HandleInner {
                module_id: module_id.into(),
                phase: Mutex::new(ModulePhase::Starting),
                degraded_reason: Mutex::new(None),
                ready_at_ms: AtomicU64::new(0),
                shutdown,
            }),
        }
    }

    /// The module id, as the manifest declares it.
    #[must_use]
    pub fn module_id(&self) -> &str {
        &self.inner.module_id
    }

    /// The current phase.
    #[must_use]
    pub fn phase(&self) -> ModulePhase {
        *self.lock(&self.inner.phase)
    }

    /// Why the module is degraded, if it is.
    #[must_use]
    pub fn degraded_reason(&self) -> Option<String> {
        self.lock(&self.inner.degraded_reason).clone()
    }

    /// Moves the phase to `ready` and records when it happened.
    ///
    /// Idempotent: calling it twice keeps the first timestamp, so
    /// `/internal/state` can report a stable `ready_at_ms`.
    pub fn mark_ready(&self) {
        let mut phase = self.lock(&self.inner.phase);
        if *phase == ModulePhase::Ready {
            return;
        }
        *phase = ModulePhase::Ready;
        drop(phase);
        *self.lock(&self.inner.degraded_reason) = None;
        let now = now_ms();
        self.inner
            .ready_at_ms
            .compare_exchange(0, now, Ordering::Relaxed, Ordering::Relaxed)
            .ok();
        // The first `ready` is the moment a `wait_ready` caller may proceed.
        // Nothing to notify: waiters poll the phase through `ready_at_ms`.
    }

    /// Moves the phase to `degraded` with `reason` (04 §1).
    ///
    /// Recovery is [`ModuleHandle::mark_ready`].
    pub fn mark_degraded(&self, reason: impl Into<String>) {
        *self.lock(&self.inner.phase) = ModulePhase::Degraded;
        *self.lock(&self.inner.degraded_reason) = Some(reason.into());
        self.inner.ready_at_ms.store(0, Ordering::Relaxed);
    }

    /// Moves the phase to `draining` (04 §2 step 6). Idempotent.
    pub fn mark_draining(&self) {
        let mut phase = self.lock(&self.inner.phase);
        if *phase != ModulePhase::Stopped {
            *phase = ModulePhase::Draining;
        }
    }

    /// Moves the phase to `stopped`; serve loops stop accepting new connections.
    ///
    /// This is what `SIGTERM` and [`ModuleHandle::request_shutdown`] lead to.
    pub fn mark_stopped(&self) {
        *self.lock(&self.inner.phase) = ModulePhase::Stopped;
    }

    /// Whether `/internal/ready` should answer 200.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.phase() == ModulePhase::Ready
    }

    /// Unix milliseconds of the first `ready`, or `0` if never ready.
    #[must_use]
    pub fn ready_at_ms(&self) -> u64 {
        self.inner.ready_at_ms.load(Ordering::Relaxed)
    }

    /// Asks a running [`crate::Sdk::serve_uds`] loop to shut down gracefully.
    ///
    /// Distinct from drain: drain keeps the process alive to answer
    /// `POST /internal/drain` repeatedly (03 §3.3), while shutdown ends the listen
    /// loop after the requests already accepted have finished.
    pub fn request_shutdown(&self) {
        self.mark_stopped();
        // A `watch` send only fails when every receiver is gone, which means no
        // loop is listening; that is not an error.
        let _ = self.inner.shutdown.send(true);
    }

    /// A receiver for the shutdown signal, for a serve loop.
    #[must_use]
    pub fn shutdown_signal(&self) -> watch::Receiver<bool> {
        self.inner.shutdown.subscribe()
    }

    /// Locks a mutex, recovering from a poisoned lock.
    ///
    /// A panic while holding the phase mutex must not turn a lifecycle query into
    /// a second panic: the state is a small enum, so the value is still consistent.
    fn lock<'a, T>(&self, mutex: &'a Mutex<T>) -> MutexGuard<'a, T> {
        mutex
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Why a [`ModuleHandle::watch_os_signals`] task ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalExit {
    /// `SIGTERM`: the host (or the container runtime) asked this generation to stop.
    ///
    /// 04 §2 step 7 is the normal source; `docker stop` and the host's supervisor both
    /// send it after the drain window.
    Terminated,
    /// `SIGINT`: a developer pressing Ctrl-C.
    Interrupted,
}

impl SignalExit {
    /// The wire spelling, for the process's last log line.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            SignalExit::Terminated => "SIGTERM",
            SignalExit::Interrupted => "SIGINT",
        }
    }
}

impl ModuleHandle {
    /// Turns `SIGTERM` and `SIGINT` into a graceful shutdown of this generation.
    ///
    /// 04 §1: "收到 SIGTERM 后进入 draining，最多等 drain.timeout_ms，然后退出". The
    /// default disposition of `SIGTERM` is to kill the process immediately, which would
    /// drop in-flight requests, leave the socket file behind (03 §3.1's fixed path would
    /// then collide with the next generation) and skip the checkpoint handover. This
    /// function installs the handler that prevents all three.
    ///
    /// The task returned by this function runs until a signal arrives, then calls
    /// [`ModuleHandle::request_shutdown`] and resolves with the signal it saw. A module
    /// must keep the `JoinHandle` alive for as long as it serves — dropping it cancels
    /// the handler — but it does not have to await it.
    ///
    /// ```no_run
    /// # async fn run(sdk: &sdk::Sdk<impl sdk::Module>) -> Result<(), Box<dyn std::error::Error>> {
    /// let signals = sdk.handle().watch_os_signals();
    /// sdk.serve_uds(sdk::ServeOptions::new("/tmp/x.sock")).await?;
    /// let _ = signals.await;
    /// # Ok(()) }
    /// ```
    ///
    /// # Panics
    ///
    /// Only on a platform where a signal handler cannot be registered, which is a
    /// process-level failure no caller could handle.
    #[cfg(unix)]
    #[must_use]
    pub fn watch_os_signals(&self) -> tokio::task::JoinHandle<SignalExit> {
        let handle = self.clone();
        tokio::spawn(async move {
            use tokio::signal::unix::{signal, SignalKind};
            let mut terminate =
                signal(SignalKind::terminate()).expect("SIGTERM can be subscribed to");
            let mut interrupt =
                signal(SignalKind::interrupt()).expect("SIGINT can be subscribed to");
            let exit = tokio::select! {
                _ = terminate.recv() => SignalExit::Terminated,
                _ = interrupt.recv() => SignalExit::Interrupted,
            };
            tracing::info!(
                module = %handle.module_id(),
                signal = exit.as_str(),
                "received a shutdown signal; finishing in-flight work before exiting (04 section 1)"
            );
            handle.request_shutdown();
            exit
        })
    }

    /// A no-op stand-in on a platform without POSIX signals.
    ///
    /// The rest of the crate compiles everywhere so a developer on Windows can still run
    /// the in-process mount and the unit tests; only the UDS runner is Unix-only in
    /// practice.
    #[cfg(not(unix))]
    #[must_use]
    pub fn watch_os_signals(&self) -> tokio::task::JoinHandle<SignalExit> {
        tokio::spawn(async { std::future::pending::<SignalExit>().await })
    }
}

/// Unix milliseconds, or `0` if the clock is before the epoch (never in practice).
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// A MediaTree business module.
///
/// See the module documentation for why [`Module::routes`] takes `Arc<Self>` and
/// where business state belongs.
pub trait Module: Send + Sync + 'static {
    /// The module's `module.json` (03 §2).
    ///
    /// The SDK reads the route table, auth levels, config keys and drain policy
    /// from here; the module keeps the document, so a test can hand in a manifest
    /// without touching the filesystem.
    fn manifest(&self) -> &ModuleManifest;

    /// Builds the business routes.
    ///
    /// Must register one handler per `routes[]` row of [`Module::manifest`], with
    /// the same id, method and path; [`crate::Sdk::new`] verifies that and refuses
    /// to mount otherwise (03 §1).
    fn routes(self: Arc<Self>) -> ModuleRoutes;

    /// The module's own readiness (03 §3.3). Defaults to ready.
    ///
    /// Override it when start-up is asynchronous: return
    /// [`Readiness::Starting`] until the database is open and the self-check has
    /// passed, then call [`ModuleHandle::mark_ready`].
    fn readiness(&self) -> Readiness {
        Readiness::Ready
    }

    /// State to hand to the next generation (03 §3.3). Defaults to nothing.
    fn state_summary(&self) -> StateSummary {
        StateSummary::default()
    }

    /// Long-running tasks the host should see (03 §6). Defaults to none.
    fn tasks(&self) -> Vec<TaskSummary> {
        Vec::new()
    }

    /// Called once after every successful config read: at start-up and again each
    /// time the host publishes `config.changed` (03 §3.4, 02 §3.2).
    ///
    /// Only keys granted by the manifest's `config_keys` are present; see
    /// [`crate::ConfigFilter`]. The callback must be cheap and must not block: it
    /// runs on the config watcher's task.
    fn on_config_changed(&self, _config: &ConfigSnapshot) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase_wire_spellings_are_the_contract_ones() {
        assert_eq!(ModulePhase::Starting.as_str(), "starting");
        assert_eq!(ModulePhase::Ready.as_str(), "ready");
        assert_eq!(ModulePhase::Degraded.as_str(), "degraded");
        assert_eq!(ModulePhase::Draining.as_str(), "draining");
        assert_eq!(ModulePhase::Stopped.as_str(), "stopped");
        assert_eq!(ModulePhase::Ready.to_string(), "ready");
        assert!(ModulePhase::Ready.accepts_new_work());
        assert!(ModulePhase::Degraded.accepts_new_work());
        assert!(!ModulePhase::Draining.accepts_new_work());
        assert!(!ModulePhase::Starting.accepts_new_work());
        // serde agrees with `as_str`, which is what keeps /internal/state and
        // GET /api/modules[].state reading the same value.
        for phase in [
            ModulePhase::Starting,
            ModulePhase::Ready,
            ModulePhase::Degraded,
            ModulePhase::Draining,
            ModulePhase::Stopped,
        ] {
            let json = serde_json::to_string(&phase).expect("serialisable");
            assert_eq!(json, format!("\"{}\"", phase.as_str()));
        }
    }

    #[test]
    fn readiness_reports_its_reason() {
        assert!(Readiness::Ready.is_ready());
        assert_eq!(Readiness::Ready.reason(), "");
        let starting = Readiness::Starting {
            reason: "opening the database".into(),
        };
        assert!(!starting.is_ready());
        assert_eq!(starting.reason(), "opening the database");
        let degraded = Readiness::Degraded {
            reason: "storaged unreachable".into(),
        };
        assert!(!degraded.is_ready());
        assert_eq!(degraded.reason(), "storaged unreachable");
    }

    #[test]
    fn handle_follows_the_lifecycle() {
        let handle = ModuleHandle::new("demo");
        assert_eq!(handle.phase(), ModulePhase::Starting);
        assert!(!handle.is_ready());
        assert_eq!(handle.ready_at_ms(), 0);

        handle.mark_ready();
        assert_eq!(handle.phase(), ModulePhase::Ready);
        assert!(handle.is_ready());
        let ready_at = handle.ready_at_ms();
        assert!(ready_at > 0);

        // Idempotent: a second `ready` keeps the first timestamp.
        handle.mark_ready();
        assert_eq!(handle.ready_at_ms(), ready_at);

        handle.mark_degraded("database gone");
        assert_eq!(handle.phase(), ModulePhase::Degraded);
        assert_eq!(handle.degraded_reason().as_deref(), Some("database gone"));
        assert!(!handle.is_ready());

        handle.mark_ready();
        assert_eq!(handle.phase(), ModulePhase::Ready);
        assert_eq!(handle.degraded_reason(), None);

        handle.mark_draining();
        assert_eq!(handle.phase(), ModulePhase::Draining);
        handle.mark_draining();
        assert_eq!(handle.phase(), ModulePhase::Draining, "idempotent");

        handle.mark_stopped();
        assert_eq!(handle.phase(), ModulePhase::Stopped);
        // Once stopped, drain does not resurrect the phase.
        handle.mark_draining();
        assert_eq!(handle.phase(), ModulePhase::Stopped);
    }

    #[tokio::test]
    async fn request_shutdown_sets_stopped_and_wakes_the_loop() {
        let handle = ModuleHandle::new("demo");
        handle.mark_ready();
        let mut signal = handle.shutdown_signal();
        assert!(!*signal.borrow());
        handle.request_shutdown();
        assert_eq!(handle.phase(), ModulePhase::Stopped);
        signal.changed().await.expect("the sender is alive");
        assert!(*signal.borrow());
    }

    #[test]
    fn task_and_state_summaries_serialise_the_contract_fields() {
        let task = TaskSummary::new("01J", "scan", "running")
            .with_checkpoint(serde_json::json!({"cursor": "c"}));
        let json = serde_json::to_value(&task).expect("serialisable");
        assert_eq!(json["id"], "01J");
        assert_eq!(json["kind"], "scan");
        assert_eq!(json["state"], "running");
        assert_eq!(json["checkpoint"]["cursor"], "c");

        // A task without a checkpoint omits the key rather than emitting null.
        let bare = serde_json::to_value(TaskSummary::new("01K", "scrape", "queued")).expect("ok");
        assert!(bare.get("checkpoint").is_none(), "{bare}");

        // The default summary is `{"checkpoint":null}`: `state_version`-compatible
        // and explicit about "nothing to hand over".
        let summary = serde_json::to_value(StateSummary::default()).expect("ok");
        assert_eq!(summary, serde_json::json!({"checkpoint": null}));
        let summary =
            serde_json::to_value(StateSummary::with_checkpoint(serde_json::json!({"n": 1})))
                .expect("ok");
        assert_eq!(summary["checkpoint"]["n"], 1);
    }

    #[test]
    fn signal_exit_names_the_posix_signal() {
        assert_eq!(SignalExit::Terminated.as_str(), "SIGTERM");
        assert_eq!(SignalExit::Interrupted.as_str(), "SIGINT");
        assert_ne!(SignalExit::Terminated, SignalExit::Interrupted);
    }

    /// The handler is installed without blocking the caller, and it only acts when a
    /// signal actually arrives — so a test can create it, confirm nothing happened, and
    /// drop it. A real `SIGTERM` is exercised end-to-end in `tests/uds.rs`.
    #[tokio::test]
    async fn watching_signals_does_not_stop_the_module_by_itself() {
        let handle = ModuleHandle::new("demo");
        let task = handle.watch_os_signals();
        assert!(!task.is_finished());
        assert_eq!(
            handle.phase(),
            ModulePhase::Starting,
            "no signal, no phase change"
        );
        task.abort();
        let _ = task.await;
    }

    #[test]
    fn a_poisoned_lock_does_not_cascade() {
        let handle = ModuleHandle::new("demo");
        let poisoner = handle.clone();
        let _ = std::thread::spawn(move || {
            let _guard = poisoner.inner.phase.lock().expect("first lock");
            panic!("poison the phase mutex on purpose");
        })
        .join();
        // The value is a small enum, so reading it after a poisoning panic is safe
        // and, more importantly, cannot turn a probe into a second panic.
        assert_eq!(handle.phase(), ModulePhase::Starting);
        handle.mark_ready();
        assert_eq!(handle.phase(), ModulePhase::Ready);
    }
}
