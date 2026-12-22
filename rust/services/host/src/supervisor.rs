//! The supervisor: spawning module processes, watching them, restarting with
//! backoff, tripping the breaker, and forwarding `SIGTERM` (task card C4a, `04-hot-swap.md` §1,
//! ADR-005).
//!
//! # What the host is
//!
//! `ADR-005`: "PID 1 是 `mt-host`（负责监管，并转发 SIGTERM）". So the host is not a
//! module: it is the process above the modules, and everything here is about keeping
//! them alive in a way an operator can reason about.
//!
//! # The decisions, and where they come from
//!
//! | decision | source |
//! |---|---|
//! | backoff 1s, 2s, 4s, 8s, 16s, 30s (ceiling) | `04 §1`, [`crate::lifecycle::backoff_for`] |
//! | 5 failures in 60 s → `disabled` | `04 §1`, [`crate::lifecycle::FailureWindow`] |
//! | core services never reach `disabled` | `04 §1`, [`crate::lifecycle::Policy::CoreService`] |
//! | 3 consecutive `/internal/ready` failures → `degraded` | `04 §1` |
//! | drain timeout → `SIGTERM`, 2 s, `SIGKILL` | `04 §1`, [`crate::lifecycle::DRAIN_KILL_GRACE`] |
//! | child env (`MT_MODULE_ID`, `MT_GEN`, `MT_SOCKET`, …) | `03 §3.1` |
//!
//! # Why `tokio::process` and not `mt-proc`
//!
//! Red line 5 says external processes go through `mt-proc`, and every *one-shot*
//! child in the rewrite does (`ffprobe`, `ffmpeg`, `docker inspect`). A supervised
//! module is a different shape: it runs for hours and its stdout must be streamed
//! into the aggregated log while it runs. `mt_proc::Child` captures output only when
//! the process exits (`wait_with_output`), so using it here would either lose every
//! log line or block a worker thread for the module's whole lifetime. The
//! reclamation guarantees are preserved instead of dropped: the child gets its own
//! process group (`process_group(0)`, the same call `mt-proc` makes), and
//! [`ModuleProcess::terminate`] sends `SIGTERM` to that group through
//! `rustix::process::kill_process_group`, which is **safe** Rust, so
//! `#![forbid(unsafe_code)]` still holds. This is recorded in
//! `docs/rust-refactor/lanes/C/C4.md` §7 as a deviation with its reason.
//!
//! # What is *not* here
//!
//! Hot swap (C8), task scheduling (C6), and the gateway's route table (C5). This
//! card starts, watches, restarts and stops processes, and reports their state.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use contracts::manifest::ModuleManifest;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{broadcast, watch, Mutex};

use crate::capabilities::{socket_path, Registry};
use crate::events::EventLog;
use crate::identity::RootKey;
use crate::lifecycle::{
    backoff_for, transition, FailureWindow, LifecycleEvent, ModuleState, Policy, ReadinessStreak,
    DRAIN_KILL_GRACE,
};
use crate::logs::{format_asctime, format_child_line, ChildLine, ChildStream, LogFile, LogLevel};
use crate::runtime_db::RuntimeDb;

/// How often the supervisor probes `/internal/ready` (04 §1 has no number; 2 s makes
/// three consecutive failures take ≤ 6 s, well inside a human's "is it up?" window).
pub const READY_PROBE_INTERVAL: Duration = Duration::from_secs(2);

/// How long `/internal/ready` may take before it counts as a failure. `03 §2`'s
/// `health.ready_timeout_ms` is the manifest's own start-up budget (10 s here); a
/// *running* module answering slowly is a failure, not a slow start.
pub const READY_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// `docker stop` kills the container after ten seconds. Everything must be gone before.
const SHUTDOWN_LIMIT: Duration = Duration::from_millis(8_800);
/// The gateway finishes the responses it is sending, for five seconds at most.
const GATEWAY_GRACE: Duration = Duration::from_secs(6);

/// What the supervisor needs to know about one module before it starts it.
#[derive(Debug, Clone)]
pub struct ModuleSpec {
    /// The validated manifest (03 §2).
    pub manifest: ModuleManifest,
    /// Absolute path of the executable the manifest's `entry` names.
    pub program: PathBuf,
    /// Arguments passed to the module binary.
    ///
    /// Empty in production: `03 §3.1` gives a module everything it needs through the
    /// environment, and a binary that needed a flag would be a second startup
    /// contract. A test uses it to run `sh -c …` as a stand-in module.
    pub args: Vec<String>,
    /// Variables this module needs on top of the common ones.
    pub env: Vec<(String, String)>,
    /// Whether the breaker may disable it (04 §1: core services never are).
    pub policy: Policy,
}

impl ModuleSpec {
    /// A spec with no arguments.
    #[must_use]
    pub fn new(manifest: ModuleManifest, program: impl Into<PathBuf>, policy: Policy) -> Self {
        Self {
            manifest,
            program: program.into(),
            args: Vec::new(),
            env: Vec::new(),
            policy,
        }
    }

    /// Sets a variable for the process.
    #[must_use]
    pub fn with_env(mut self, name: &str, value: impl Into<String>) -> Self {
        self.env.push((name.to_string(), value.into()));
        self
    }

    /// Adds arguments, for a test that runs `sh -c …` as a stand-in module.
    #[must_use]
    pub fn with_args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args = args.into_iter().map(Into::into).collect();
        self
    }

    /// The manifest's id.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.manifest.id
    }

    /// `storaged` verifies callers and `gateway` signs for its targets, so only those
    /// two receive the root key.
    fn holds_root_key(&self) -> bool {
        self.policy == Policy::CoreService && matches!(self.id(), "storaged" | "gateway")
    }
}

/// One state transition, as published to the event bus and recorded in runtime.db.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateChange {
    /// Module id.
    pub module: String,
    /// Previous state.
    pub from: ModuleState,
    /// New state.
    pub to: ModuleState,
    /// The generation the transition refers to.
    pub generation: u64,
    /// Why, when the transition was a failure.
    pub error: Option<String>,
}

/// What a supervised module looks like from outside.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleStatus {
    /// Module id.
    pub id: String,
    /// `module.json`'s `kind`.
    pub kind: String,
    /// App-package version (ADR-009).
    pub version: String,
    /// Lifecycle state (`03 §7`).
    pub state: ModuleState,
    /// Current generation.
    pub generation: u64,
    /// Most recent error, when the last transition was a failure.
    pub last_error: Option<String>,
    /// Whether the breaker disabled it (an operator must `enable`).
    pub needs_operator: bool,
    /// Contract ids of the routes its manifest declares.
    pub routes: Vec<String>,
}

/// Why a module could not be started.
#[derive(Debug)]
pub enum SupervisorError {
    /// The executable could not be spawned (missing, not executable).
    Spawn {
        /// Module id.
        module: String,
        /// The underlying error.
        detail: String,
    },
    /// A transition §1 does not allow was attempted. Always a supervisor bug.
    RefusedTransition {
        /// Module id.
        module: String,
        /// The refusal.
        detail: String,
    },
    /// `runtime.db` or the log file rejected a write.
    State {
        /// What failed.
        detail: String,
    },
}

impl std::fmt::Display for SupervisorError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SupervisorError::Spawn { module, detail } => {
                write!(formatter, "cannot start `{module}`: {detail}")
            }
            SupervisorError::RefusedTransition { module, detail } => {
                write!(formatter, "`{module}`: {detail}")
            }
            SupervisorError::State { detail } => write!(formatter, "{detail}"),
        }
    }
}

impl std::error::Error for SupervisorError {}

/// A running module process.
///
/// `Drop` does **not** kill it: the supervisor owns termination explicitly so a
/// restart can decide between `SIGTERM`, drain and `SIGKILL`. What `Drop` does do is
/// log, because a dropped handle with a live child is a supervisor bug that must be
/// visible rather than leak silently.
pub struct ModuleProcess {
    module: String,
    generation: u64,
    child: tokio::process::Child,
    /// The child is its own group leader (`process_group(0)`), so the group id is
    /// the pid. `None` before the pid is known or after the child was reaped.
    group: Option<u32>,
    started_at: Instant,
}

impl std::fmt::Debug for ModuleProcess {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ModuleProcess")
            .field("module", &self.module)
            .field("generation", &self.generation)
            .field("group", &self.group)
            .finish()
    }
}

impl ModuleProcess {
    /// The child's pid, when it is still known.
    pub fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    /// The process group id this handle signals.
    #[must_use]
    pub fn group(&self) -> Option<u32> {
        self.group
    }

    /// The module id.
    #[must_use]
    pub fn module(&self) -> &str {
        &self.module
    }

    /// The generation this process serves.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// How long it has been running.
    #[must_use]
    pub fn uptime(&self) -> Duration {
        self.started_at.elapsed()
    }

    /// Sends `SIGTERM` to the process group, then `SIGKILL` after `grace`.
    ///
    /// The group signal matters: a module that spawned a helper would otherwise
    /// leave it running, and since the host is PID 1 the orphan is adopted and lives
    /// until the container stops.
    pub async fn terminate(&mut self, grace: Duration) {
        signal_group(self.group, Signal::Term);
        match tokio::time::timeout(grace, self.child.wait()).await {
            Ok(Ok(_status)) => {}
            _ => {
                // Either the grace period elapsed or `wait` failed; a group SIGKILL
                // is the only remaining lever.
                signal_group(self.group, Signal::Kill);
                let _ = self.child.wait().await;
            }
        }
        self.group = None;
    }

    /// Waits for the child to exit and returns `(exit_code, uptime)`.
    ///
    /// `exit_code` is `None` when it died from a signal — which is how a
    /// `SIGKILL`ed generation is distinguished from one that exited `1`.
    pub async fn wait(&mut self) -> (Option<i32>, Duration) {
        let started = self.started_at;
        let status = self.child.wait().await;
        let code = match status {
            Ok(status) => status.code(),
            Err(_) => None,
        };
        self.group = None;
        (code, started.elapsed())
    }

    /// Polls for an exit without waiting (`Child::try_wait`).
    ///
    /// `None` means "still running"; `Some(code)` is the same shape as [`Self::wait`].
    /// This is what the host's exit watcher uses: a module runs for hours, so the
    /// watcher must not block a task per module for that whole time, and the
    /// supervisor must keep answering `/api/modules` meanwhile.
    ///
    /// The process group is forgotten once the child is reaped, so the handle's
    /// `Drop` cannot `SIGKILL` a group id the kernel has already recycled.
    pub fn try_wait(&mut self) -> Option<Option<i32>> {
        match self.child.try_wait() {
            Ok(Some(status)) => {
                self.group = None;
                Some(status.code())
            }
            Ok(None) => None,
            // A reaped-but-unreadable status means it is gone; report an exit rather
            // than pretending a dead process is alive forever.
            Err(_) => {
                self.group = None;
                Some(None)
            }
        }
    }
}

impl Drop for ModuleProcess {
    fn drop(&mut self) {
        if self.group.is_some() {
            // A live group outliving its handle would be an orphan; the supervisor is
            // expected to `terminate()` first, so this is the loud path.
            signal_group(self.group, Signal::Kill);
        }
    }
}

/// The two signals the supervisor sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Signal {
    Term,
    Kill,
}

/// `kill(-group, sig)` through `rustix`, which is safe Rust, so no `unsafe` block is
/// needed and red line 6 (`#![forbid(unsafe_code)]`) is untouched.
fn signal_group(group: Option<u32>, signal: Signal) {
    #[cfg(unix)]
    {
        use rustix::process::{kill_process_group, Pid, Signal as RxSignal};
        let Some(group) = group else {
            return;
        };
        let Ok(raw) = i32::try_from(group) else {
            return;
        };
        let Some(pid) = Pid::from_raw(raw) else {
            return;
        };
        let sig = match signal {
            Signal::Term => RxSignal::TERM,
            Signal::Kill => RxSignal::KILL,
        };
        // ESRCH (the group is already gone) and EPERM (not ours) are both expected
        // and both mean "nothing left to do".
        let _ = kill_process_group(pid, sig);
    }
    #[cfg(not(unix))]
    {
        let _ = (group, signal);
    }
}

/// How the supervisor builds a child's command line.
///
/// A separate value so a test can run a real process (`/bin/sh`, `/bin/sleep`)
/// without inventing a `module.json`, and so the production path is one place that
/// applies `03 §3.1`'s environment.
#[derive(Clone)]
pub struct SpawnPlan {
    /// The executable.
    pub program: PathBuf,
    /// Arguments.
    pub args: Vec<String>,
    /// Environment entries added to the inherited set.
    pub env: Vec<(String, String)>,
    /// Inherited entries the child must not see.
    pub env_remove: Vec<std::ffi::OsString>,
    /// Working directory.
    pub cwd: Option<PathBuf>,
}

/// Without the environment, which carries tokens and the administrator's password.
impl std::fmt::Debug for SpawnPlan {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SpawnPlan")
            .field("program", &self.program)
            .field("args", &self.args)
            .finish_non_exhaustive()
    }
}

impl SpawnPlan {
    /// The environment of `03 §3.1` for one module generation.
    #[must_use]
    pub fn for_module(
        spec: &ModuleSpec,
        generation: u64,
        paths: &HostPaths,
        root: &RootKey,
    ) -> Self {
        let id = spec.id();
        let mut env = vec![
            ("MT_MODULE_ID", id.to_string()),
            ("MT_GEN", generation.to_string()),
            ("MT_SOCKET", text(&paths.socket_of(id, generation))),
            ("MT_HOST_SOCKET", text(&paths.host_socket)),
            ("MT_STORAGED_SOCKET", text(&paths.storaged_socket)),
            ("MT_INTERNAL_TOKEN", root.token(id, generation)),
            ("MT_DATA_DIR", text(&paths.data_dir)),
            ("MT_MEDIA_ROOT", text(&paths.media_root)),
            ("MT_DB_PATH", text(&paths.db_path)),
            ("MT_RUNTIME_DB_PATH", text(&paths.runtime_db_path)),
            ("MT_LOG_FORMAT", "json".to_string()),
        ];
        if spec.holds_root_key() {
            env.push(("MT_INTERNAL_ROOT", root.to_hex().to_string()));
        }
        if id == "gateway" && spec.policy == Policy::CoreService {
            env.extend(gateway_settings(std::env::vars_os()));
        }
        Self {
            program: spec.program.clone(),
            args: spec.args.clone(),
            env: env
                .into_iter()
                .map(|(key, value)| (key.to_string(), value))
                .chain(spec.env.iter().cloned())
                .collect(),
            env_remove: withheld_variables(id, std::env::vars_os().map(|(key, _)| key)),
            cwd: spec.program.parent().map(Path::to_path_buf),
        }
    }

    /// A plain command, for tests.
    #[must_use]
    pub fn command(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            env: Vec::new(),
            env_remove: Vec::new(),
            cwd: None,
        }
    }

    /// Appends an argument.
    #[must_use]
    pub fn with_arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }
}

fn text(path: &Path) -> String {
    path.display().to_string()
}

/// The variables only the gateway reads, under the exact names it looks for: the host
/// accepts them in any case, as Python did.
fn gateway_settings(
    inherited: impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> Vec<(&'static str, String)> {
    inherited
        .filter_map(|(name, value)| {
            let name = name.to_str()?.to_ascii_uppercase();
            let canonical = ["AUTH_USER", "AUTH_PASS", "TRUSTED_PROXIES"]
                .into_iter()
                .find(|canonical| *canonical == name)?;
            Some((canonical, value.into_string().ok()?))
        })
        .collect()
}

/// The names among `inherited` that `module` must not see.
///
/// The account variables belong to the gateway and the TMDB keys are served through
/// `/internal/config` by manifest permission. Names are matched case-insensitively
/// because that is how the settings are read.
fn withheld_variables(
    module: &str,
    inherited: impl Iterator<Item = std::ffi::OsString>,
) -> Vec<std::ffi::OsString> {
    inherited
        .filter(
            |name| match name.to_string_lossy().to_ascii_uppercase().as_str() {
                "MT_INTERNAL_ROOT" | "TMDB_API_KEY" | "TMDB_ACCESS_TOKEN" => true,
                "AUTH_USER" | "AUTH_PASS" | "AUTH_PASSWORD_HASH" => module != "gateway",
                _ => false,
            },
        )
        .collect()
}

/// The paths the host hands to its children (`03 §3.1`).
#[derive(Debug, Clone)]
pub struct HostPaths {
    /// `/run/mediatree` in production.
    pub run_root: PathBuf,
    /// `MT_HOST_SOCKET`.
    pub host_socket: PathBuf,
    /// `MT_STORAGED_SOCKET`.
    pub storaged_socket: PathBuf,
    /// `MT_DATA_DIR`.
    pub data_dir: PathBuf,
    /// `MT_MEDIA_ROOT`.
    pub media_root: PathBuf,
    /// `MT_DB_PATH` (`browser.db`).
    pub db_path: PathBuf,
    /// `MT_RUNTIME_DB_PATH`.
    pub runtime_db_path: PathBuf,
}

impl HostPaths {
    /// Uses `run_root` for every socket.
    #[must_use]
    pub fn with_run_root(mut self, run_root: impl Into<PathBuf>) -> Self {
        self.run_root = run_root.into();
        self.host_socket = self.run_root.join("host/internal.sock");
        self.storaged_socket = self.run_root.join("storaged/internal.sock");
        self
    }

    /// Where `module`'s `generation` listens. `storaged` keeps one address, because every
    /// other process learns it once, at start.
    #[must_use]
    pub fn socket_of(&self, module: &str, generation: u64) -> PathBuf {
        if module == "storaged" {
            self.storaged_socket.clone()
        } else {
            socket_path(&self.run_root, module, generation)
        }
    }

    /// The production layout under `data_dir`, with the container's defaults.
    #[must_use]
    pub fn for_data_dir(data_dir: impl Into<PathBuf>) -> Self {
        let data_dir = data_dir.into();
        Self {
            run_root: PathBuf::new(),
            host_socket: PathBuf::new(),
            storaged_socket: PathBuf::new(),
            db_path: data_dir.join("browser.db"),
            runtime_db_path: data_dir.join("runtime.db"),
            media_root: std::env::var("MT_MEDIA_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|_| PathBuf::from("/media")),
            data_dir,
        }
        .with_run_root(crate::run_dir::DEFAULT)
    }
}

/// The supervisor's view of one module.
#[derive(Debug)]
struct Slot {
    spec: ModuleSpec,
    state: ModuleState,
    generation: u64,
    streak: ReadinessStreak,
    failures: FailureWindow,
    last_error: Option<String>,
    /// How many consecutive failures, which is the backoff index.
    consecutive_failures: u32,
    process: Option<ModuleProcess>,
    /// When this generation came up, so `03 §2`'s `health.ready_timeout_ms` can be
    /// applied to failed probes (a module that is slow to boot is not a crash).
    started_at: Option<Instant>,
}

impl Slot {
    fn new(spec: ModuleSpec, generation: u64) -> Self {
        Self {
            spec,
            state: ModuleState::Stopped,
            generation,
            streak: ReadinessStreak::new(),
            failures: FailureWindow::new(),
            last_error: None,
            consecutive_failures: 0,
            process: None,
            started_at: None,
        }
    }

    /// Whether `health.ready_timeout_ms` has elapsed since this generation started.
    ///
    /// `03 §2` calls it the module's start-up budget; a failed probe inside it means
    /// "still starting", and only a probe after it may move `starting` to `crashloop`.
    fn startup_budget_elapsed(&self, clock: &dyn Clock) -> bool {
        let Some(started) = self.started_at else {
            // No known start time (a slot a test drove by hand): treat the budget as
            // spent, so the documented `starting → crashloop` arrow still fires.
            return true;
        };
        // The injected clock, not `Instant::now`: a unit test that advances a
        // `ManualClock` must be able to age the budget out without sleeping 10 s.
        let elapsed = clock
            .now()
            .checked_duration_since(started)
            .unwrap_or_default();
        elapsed >= Duration::from_millis(u64::from(self.spec.manifest.health.ready_timeout_ms))
    }

    fn status(&self) -> ModuleStatus {
        ModuleStatus {
            id: self.spec.manifest.id.clone(),
            kind: self.spec.manifest.kind.as_str().to_string(),
            version: self.spec.manifest.version.clone(),
            state: self.state,
            generation: self.generation,
            last_error: self.last_error.clone(),
            needs_operator: self.state.needs_operator(),
            routes: self
                .spec
                .manifest
                .routes
                .iter()
                .map(|route| route.id.clone())
                .collect(),
        }
    }
}

/// What a caller can ask the supervisor to do.
///
/// # `Enable` versus `Retry`, and why the difference is load-bearing
///
/// `04 §7` item 4 and `02 §4` both say a `disabled` module stays `disabled` until a
/// human enables it, and [`ModuleState::needs_operator`] is what
/// `GET /api/modules` reports. That only holds if the **automatic** backoff retry is
/// not the same operation as an **operator** enable:
///
/// * [`Command::Enable`] is the operator's word. On a `disabled` module it clears
///   the breaker ([`FailureWindow::reset`]) and starts a new generation, because
///   "需要人工启用" means the human reset it, not just the process.
/// * [`Command::Retry`] is the backoff timer expiring. It is
///   [`LifecycleEvent::BackoffElapsed`], it never touches the breaker, and it is
///   **refused** from `disabled` — so a module the breaker shut down cannot come
///   back on its own no matter how many retries were already in flight when it
///   tripped.
///
/// Before this split the two shared `Enable`, which made `disabled` a state that
/// lasted until the next scheduled retry (measured: the demo's 3.4 timeline at
/// `+0 ms`) — the P1 report's defect 4.
#[derive(Debug, Clone)]
pub enum Command {
    /// `POST /api/modules/{id}/enable`, and the initial start: **operator** intent.
    /// Clears the breaker when the module is `disabled`.
    Enable {
        /// Module id.
        module: String,
    },
    /// `POST /api/modules/{id}/disable`.
    Disable {
        /// Module id.
        module: String,
    },
    /// `POST /api/modules/{id}/restart`: an operator restart. Does **not** clear the
    /// breaker, and is refused on a `disabled` module (`Enable` is the way back).
    Restart {
        /// Module id.
        module: String,
    },
    /// The backoff delay of `04 §1` elapsed: try once more, breaker untouched.
    ///
    /// Refused from `disabled`, which is what makes the breaker stick.
    Retry {
        /// Module id.
        module: String,
    },
    /// The host is shutting down: everything gets `SIGTERM` in turn.
    Shutdown,
}

/// The supervisor's handle.
///
/// A thin `Arc<Inner>` wrapper so a restart task can hold the supervisor for as long
/// as it needs (`tokio::spawn` requires `'static`) without the card having to make
/// every method take `self: &Arc<Self>`. `Clone` shares the same state, which is the
/// point.
///
/// Everything lives in [`Inner`]: no `static`, no `Lazy` (06 red line 4). The
/// `Mutex` there is a *field*, exactly like `mt_proc::Concurrency`'s counter.
#[derive(Debug, Clone)]
pub struct Supervisor {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    slots: Mutex<BTreeMap<String, Slot>>,
    paths: HostPaths,
    root: RootKey,
    changes: broadcast::Sender<StateChange>,
    /// Counts state and generation changes; the gateway long-polls on it.
    revision: watch::Sender<u64>,
    /// Where transitions are persisted and logged. All three are optional so a unit
    /// test can exercise the state machine without a database or a file.
    recordings: Mutex<Recorder>,
    /// Set once the host is stopping: nothing may start any more.
    closing: AtomicBool,
    /// The clock, injected so the backoff window is testable without sleeping 60 s.
    clock: Box<dyn Clock + Send + Sync>,
}

/// A recording sink for transitions: `runtime.db` + the aggregated log.
#[derive(Debug, Default)]
pub struct Recorder {
    /// `runtime.db` and the event log.
    pub events: Option<EventLog>,
    /// The log file.
    pub log: Option<Arc<std::sync::Mutex<LogFile>>>,
    /// The capability registry, so a state change flips resolution immediately.
    pub registry: Option<Arc<std::sync::Mutex<Registry>>>,
    /// Tasks, which a process that ends leaves interrupted.
    pub tasks: Option<crate::tasks::Tasks>,
}

impl Recorder {
    /// A recorder that persists nothing (unit tests of the state machine).
    #[must_use]
    pub fn none() -> Self {
        Self::default()
    }

    fn runtime(&self) -> Option<&Arc<std::sync::Mutex<RuntimeDb>>> {
        self.events.as_ref().map(EventLog::runtime)
    }

    /// Records one transition everywhere that cares.
    fn record(&self, change: &StateChange) {
        if let Some(events) = &self.events {
            if let Err(error) = events.record_transition(change) {
                eprintln!("host: 无法记录模块 {} 的状态：{error}", change.module);
            }
        }
        if let Some(registry) = &self.registry {
            let mut registry = lock(registry);
            if change.to.is_running() {
                registry.set_generation(&change.module, change.generation);
            } else {
                registry.clear_generation(&change.module);
            }
        }
        if let Some(tasks) = &self.tasks {
            match change.to {
                ModuleState::Stopped | ModuleState::Crashloop | ModuleState::Disabled => {
                    tasks.interrupt(&change.module, change.generation);
                }
                ModuleState::Starting => {
                    tasks.interrupt(&change.module, change.generation.saturating_sub(1));
                }
                ModuleState::Ready | ModuleState::Degraded | ModuleState::Draining => {}
            }
        }
        if let Some(log) = &self.log {
            let message = format!(
                "{} -> {}{}",
                change.from,
                change.to,
                change
                    .error
                    .as_ref()
                    .map(|error| format!(" ({error})"))
                    .unwrap_or_default()
            );
            let line = format_child_line(
                &format_asctime(now_unix(), 0),
                &ChildLine {
                    source: format!("host@{}", change.generation),
                    stream: if change.error.is_some() {
                        ChildStream::Stderr
                    } else {
                        ChildStream::Stdout
                    },
                    level: if change.error.is_some() {
                        LogLevel::Warning
                    } else {
                        LogLevel::Info
                    },
                    message: format!("module `{}` {message}", change.module),
                },
            );
            if let Ok(mut log) = log.lock() {
                let _ = log.write_line(&line);
            }
        }
    }
}

/// A monotone clock, so a test can advance the breaker window without waiting.
pub trait Clock: std::fmt::Debug {
    /// The current instant.
    fn now(&self) -> Instant;
}

/// The real clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// A clock a test can move by hand.
#[derive(Debug)]
pub struct ManualClock {
    now: std::sync::Mutex<Instant>,
}

impl ManualClock {
    /// Starts at `Instant::now()`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            now: std::sync::Mutex::new(Instant::now()),
        }
    }

    /// Advances the clock.
    pub fn advance(&self, by: Duration) {
        let mut now = lock(&self.now);
        *now += by;
    }
}

impl Default for ManualClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Instant {
        *lock(&self.now)
    }
}

impl Supervisor {
    /// Builds a supervisor over `paths`.
    #[must_use]
    pub fn new(paths: HostPaths, root: RootKey) -> Self {
        let (changes, _receiver) = broadcast::channel(256);
        Self {
            inner: Arc::new(Inner {
                slots: Mutex::new(BTreeMap::new()),
                paths,
                root,
                changes,
                revision: watch::Sender::new(1),
                recordings: Mutex::new(Recorder::none()),
                closing: AtomicBool::new(false),
                clock: Box::new(SystemClock),
            }),
        }
    }

    /// Replaces the clock (tests).
    #[must_use]
    pub fn with_clock(mut self, clock: Box<dyn Clock + Send + Sync>) -> Self {
        let inner =
            Arc::get_mut(&mut self.inner).expect("with_clock runs before the handle is shared");
        inner.clock = clock;
        self
    }

    /// Installs the persistence sinks.
    pub async fn install_recorder(&self, recorder: Recorder) {
        *self.inner.recordings.lock().await = recorder;
    }

    /// The state-change stream (`module.state_changed`, 02 §3.2).
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<StateChange> {
        self.inner.changes.subscribe()
    }

    /// Hands the live generation handle over to the caller (C8's swap, C9's demo).
    ///
    /// Hot swap needs to keep a superseded generation alive after its state has
    /// moved on: 04 §2 row 3 requires the old generation to still be draining and
    /// unreclaimed so a crashlooping replacement can be rolled back to it. The
    /// supervisor's slot cannot model that on its own - the slot tracks one
    /// current generation - so ownership of the process is transferred out rather
    /// than shared.
    ///
    /// After this call the slot no longer owns the process: it will not reap it,
    /// will not restart it, and its state no longer reflects it. The caller is
    /// responsible for stopping it. Returns `None` when the module has no running
    /// process, which includes the case where it was already handed over or has
    /// already been reaped.
    pub async fn take_process(&self, module_id: &str) -> Option<ModuleProcess> {
        let mut slots = self.inner.slots.lock().await;
        slots
            .get_mut(module_id)
            .and_then(|slot| slot.process.take())
    }

    /// The paths the host hands to children.
    #[must_use]
    pub fn paths(&self) -> &HostPaths {
        &self.inner.paths
    }

    fn announce(&self, change: StateChange) {
        self.inner.revision.send_modify(|revision| *revision += 1);
        let _ = self.inner.changes.send(change);
    }

    /// Follows the change counter, starting at 1.
    #[must_use]
    pub fn watch_revision(&self) -> watch::Receiver<u64> {
        self.inner.revision.subscribe()
    }

    /// The key every internal token derives from.
    #[must_use]
    pub fn root_key(&self) -> &RootKey {
        &self.inner.root
    }

    /// The generation `module` is on. Waits out a spawn in progress, so a child that
    /// calls back immediately is already known.
    pub async fn generation_of(&self, module: &str) -> Option<u64> {
        let slots = self.inner.slots.lock().await;
        slots
            .get(module)
            .map(|slot| slot.generation)
            .filter(|generation| *generation > 0)
    }

    /// The manifest `module` was declared with.
    pub async fn manifest(&self, module: &str) -> Option<ModuleManifest> {
        let slots = self.inner.slots.lock().await;
        slots.get(module).map(|slot| slot.spec.manifest.clone())
    }

    /// What `module` was declared with.
    pub async fn spec(&self, module: &str) -> Option<ModuleSpec> {
        let slots = self.inner.slots.lock().await;
        slots.get(module).map(|slot| slot.spec.clone())
    }

    /// Where `module`'s `generation` listens.
    #[must_use]
    pub fn socket_of(&self, module: &str, generation: u64) -> PathBuf {
        self.inner.paths.socket_of(module, generation)
    }

    /// The module's own start-up budget: `03 §2`'s `health.ready_timeout_ms`.
    ///
    /// The probe loop needs it to tell "still booting" from "not ready": a module that
    /// opens a database or instantiates a Wasm store takes longer than one 2 s tick,
    /// and judging it immediately would turn a slow start into `crashloop`.
    pub async fn ready_timeout(&self, module: &str) -> Option<Duration> {
        let slots = self.inner.slots.lock().await;
        slots.get(module).map(|slot| {
            Duration::from_millis(u64::from(slot.spec.manifest.health.ready_timeout_ms))
        })
    }

    /// Non-blocking exit check for one module's child, for the host's exit watcher.
    ///
    /// Returns `None` while the process is alive (or when the module has no process),
    /// `Some(code)` once it has been reaped. The caller feeds that to
    /// [`Supervisor::record_exit`], which is the only place the backoff and breaker
    /// see it — so "the process died" and "the supervisor decided what to do about
    /// it" stay one call apart.
    ///
    /// Reaping here rather than in `record_exit` is deliberate: `try_wait` is what
    /// tells the OS the status was collected, and calling it twice would return
    /// `None` the second time on some platforms.
    pub async fn poll_exit(&self, module: &str) -> Option<Option<i32>> {
        let mut slots = self.inner.slots.lock().await;
        slots
            .get_mut(module)
            .and_then(|slot| slot.process.as_mut())
            .and_then(ModuleProcess::try_wait)
    }

    /// Makes a module known without starting it. For a known one, `spec` applies from the
    /// next start on.
    pub async fn declare(&self, spec: ModuleSpec) {
        let mut slots = self.inner.slots.lock().await;
        if let Some(slot) = slots.get_mut(spec.id()) {
            slot.spec = spec;
            return;
        }
        // Generations go on counting across restarts of the host, so that records and
        // tokens of an earlier process never match a later one.
        let recordings = self.inner.recordings.lock().await;
        let last = recordings
            .runtime()
            .and_then(|runtime| lock(runtime).highest_generation(spec.id()).ok()?)
            .unwrap_or(0);
        slots.insert(spec.id().to_string(), Slot::new(spec, last));
    }

    /// Stops a module and forgets it.
    pub async fn remove(&self, module: &str) {
        self.stop(module).await;
        self.inner.slots.lock().await.remove(module);
        self.inner.revision.send_modify(|revision| *revision += 1);
    }

    /// Waits until none of `modules` is starting any more, but no longer than `limit`.
    pub async fn settle(&self, modules: &[String], limit: Duration) {
        let mut revisions = self.watch_revision();
        let settled = async {
            loop {
                revisions.mark_unchanged();
                let starting = self.statuses().await.into_iter().any(|status| {
                    status.state == ModuleState::Starting && modules.contains(&status.id)
                });
                if !starting || revisions.changed().await.is_err() {
                    return;
                }
            }
        };
        let _ = tokio::time::timeout(limit, settled).await;
    }

    /// Every declared module's status, ordered by id (`GET /api/modules`, 03 §7).
    pub async fn statuses(&self) -> Vec<ModuleStatus> {
        let slots = self.inner.slots.lock().await;
        slots.values().map(Slot::status).collect()
    }

    /// One module's status.
    pub async fn status(&self, module: &str) -> Option<ModuleStatus> {
        let slots = self.inner.slots.lock().await;
        slots.get(module).map(Slot::status)
    }

    /// The pid of `module`'s live process.
    ///
    /// Exposed for two callers only: a kill test (`08 §4.4`'s crash isolation needs
    /// the pid to signal) and `/api/modules`' diagnostics. Returning `None` for a
    /// stopped module keeps the "no process" case explicit rather than a stale pid
    /// that could be reused by an unrelated process.
    pub async fn process_pid(&self, module: &str) -> Option<u32> {
        let slots = self.inner.slots.lock().await;
        slots
            .get(module)
            .and_then(|slot| slot.process.as_ref().and_then(ModuleProcess::pid))
    }

    /// Whether `module` currently has a live process handle.
    pub async fn has_process(&self, module: &str) -> bool {
        let slots = self.inner.slots.lock().await;
        slots
            .get(module)
            .map(|slot| slot.process.is_some())
            .unwrap_or(false)
    }

    /// One module's state, for the gateway's route table (C5).
    pub async fn state_of(&self, module: &str) -> Option<ModuleState> {
        let slots = self.inner.slots.lock().await;
        slots.get(module).map(|slot| slot.state)
    }

    /// Starts a module, taking `stopped`/`disabled`/`crashloop` → `starting` and
    /// spawning the process.
    ///
    /// # Errors
    ///
    /// [`SupervisorError::Spawn`] when the executable cannot be started. The state
    /// machine has already moved to `crashloop` in that case, because "could not
    /// even exec" is a failure like any other.
    pub async fn start(&self, module: &str) -> Result<u64, SupervisorError> {
        self.apply_command(Command::Enable {
            module: module.to_string(),
        })
        .await
    }

    /// Applies one operator command.
    ///
    /// This is the only entry point that can create a process, which is what keeps
    /// "who may start a module" a single question with a single answer.
    ///
    /// # Errors
    ///
    /// [`SupervisorError`] when the spawn, the state machine or the recorder fails.
    pub async fn apply_command(&self, command: Command) -> Result<u64, SupervisorError> {
        let (module, event) = match &command {
            Command::Enable { module } => (module.clone(), LifecycleEvent::Enable),
            Command::Disable { module } => (module.clone(), LifecycleEvent::Disable),
            Command::Restart { module } => (module.clone(), LifecycleEvent::Restart),
            // `04 §1`'s backoff timer. Its own event, so `disabled` can refuse it.
            Command::Retry { module } => (module.clone(), LifecycleEvent::BackoffElapsed),
            Command::Shutdown => {
                self.shutdown().await;
                return Ok(0);
            }
        };
        // One critical section from the transition to the `generations` row: an observer
        // must never see a generation that has no pid and no record yet. `spawn` is a
        // synchronous fork/exec, so holding the lock across it costs milliseconds.
        let mut slots = self.inner.slots.lock().await;
        if self.inner.closing.load(Ordering::SeqCst) {
            return Err(SupervisorError::State {
                detail: "the host is stopping".to_string(),
            });
        }
        let slot = slots
            .get_mut(&module)
            .ok_or_else(|| SupervisorError::State {
                detail: format!("unknown module `{module}`"),
            })?;
        let previous = slot.state;

        // Only an operator `enable` resets the breaker; `Restart` and `Retry` must not,
        // or `disabled` would last until the next timer.
        if matches!(event, LifecycleEvent::Enable) && slot.state == ModuleState::Disabled {
            slot.failures.reset();
            slot.consecutive_failures = 0;
        }
        if matches!(event, LifecycleEvent::Enable) && slot.state.is_running() {
            return Ok(slot.generation);
        }
        // A backoff timer only ever starts a `crashloop` module; in any other state it
        // is stale.
        if matches!(event, LifecycleEvent::BackoffElapsed) && slot.state != ModuleState::Crashloop {
            return Ok(slot.generation);
        }

        let next = transition(slot.state, &event, &slot.streak).map_err(|refused| {
            SupervisorError::RefusedTransition {
                module: module.clone(),
                detail: refused.to_string(),
            }
        })?;
        if next == slot.state
            && !matches!(
                event,
                LifecycleEvent::Enable | LifecycleEvent::Restart | LifecycleEvent::BackoffElapsed
            )
        {
            return Ok(slot.generation);
        }
        slot.streak.reset();
        if let Some(mut process) = slot.process.take() {
            tokio::spawn(async move { process.terminate(DRAIN_KILL_GRACE).await });
        }
        if matches!(event, LifecycleEvent::Disable) {
            slot.state = ModuleState::Stopped;
            let change = StateChange {
                module: module.clone(),
                from: previous,
                to: ModuleState::Stopped,
                generation: slot.generation,
                error: None,
            };
            let recordings = self.inner.recordings.lock().await;
            recordings.record(&change);
            self.announce(change);
            return Ok(slot.generation);
        }
        self.spawn_generation(slot).await
    }

    /// Spawns the slot's next generation and publishes it, or records the failure.
    async fn spawn_generation(&self, slot: &mut Slot) -> Result<u64, SupervisorError> {
        slot.generation = slot.generation.saturating_add(1);
        let generation = slot.generation;
        let plan =
            SpawnPlan::for_module(&slot.spec, generation, &self.inner.paths, &self.inner.root);
        let run_root = &self.inner.paths.run_root;
        let prepared = std::fs::create_dir_all(run_root)
            .map_err(|error| error.to_string())
            .and_then(|()| crate::run_dir::private(&run_root.join(slot.spec.id())));
        let spawned =
            prepared.and_then(|()| spawn_process(&plan).map_err(|error| error.to_string()));
        match spawned {
            Ok(process) => {
                slot.process = Some(process);
                slot.state = ModuleState::Starting;
                // `health.ready_timeout_ms` is measured from the spawn, not from `declare`.
                slot.started_at = Some(self.inner.clock.now());
                self.record_started(slot, generation).await;
                Ok(generation)
            }
            Err(detail) => {
                slot.last_error = Some(detail.clone());
                slot.failures.record(self.inner.clock.now());
                slot.consecutive_failures = slot.consecutive_failures.saturating_add(1);
                self.escalate_or_crashloop(slot, ModuleState::Starting, Some(detail.clone()))
                    .await;
                Err(SupervisorError::Spawn {
                    module: slot.spec.manifest.id.clone(),
                    detail,
                })
            }
        }
    }

    /// Records the `* → starting` transition and the generation row.
    async fn record_started(&self, slot: &mut Slot, generation: u64) {
        let change = StateChange {
            module: slot.spec.manifest.id.clone(),
            from: ModuleState::Stopped,
            to: ModuleState::Starting,
            generation,
            error: None,
        };
        let recordings = self.inner.recordings.lock().await;
        if let Some(runtime) = recordings.runtime() {
            let runtime = lock(runtime);
            let _ = runtime.record_generation_started(
                &slot.spec.manifest.id,
                generation,
                ModuleState::Starting.as_str(),
            );
            let _ = runtime.upsert_module(&crate::runtime_db::ModuleRecord {
                id: slot.spec.manifest.id.clone(),
                kind: slot.spec.manifest.kind.as_str().to_string(),
                version: slot.spec.manifest.version.clone(),
                state: ModuleState::Starting.as_str().to_string(),
                generation,
                entry: slot.spec.manifest.entry.clone(),
                hot_swap: slot.spec.manifest.hot_swap.as_str().to_string(),
                last_error: None,
            });
        }
        recordings.record(&change);
        drop(recordings);
        self.announce(change);
    }

    /// The failure path: `crashloop` with backoff, or `disabled` when the breaker
    /// trips (04 §1's bottom arrow).
    ///
    /// Core services never reach `disabled` (`Policy::CoreService`), they keep
    /// retrying at the 30 s ceiling.
    ///
    /// Returns the state it settled on, so a caller can tell "a retry is due" from
    /// "the breaker took over". Scheduling a retry after the `disabled` branch is the
    /// second half of the P1 report's defect 4: even with [`Command::Retry`] the
    /// timer would fire on a module that must not come back by itself, and an
    /// operator watching the log would see a stream of refusals instead of one
    /// decision.
    async fn escalate_or_crashloop(
        &self,
        slot: &mut Slot,
        from: ModuleState,
        error: Option<String>,
    ) -> ModuleState {
        slot.streak.reset();
        let next = if slot.failures.tripped() && slot.spec.policy.disables_on_breach() {
            ModuleState::Disabled
        } else {
            ModuleState::Crashloop
        };
        let generation = slot.generation;
        let change = StateChange {
            module: slot.spec.manifest.id.clone(),
            from,
            to: next,
            generation,
            error,
        };
        slot.state = next;
        let recordings = self.inner.recordings.lock().await;
        if let Some(runtime) = recordings.runtime() {
            let _ = lock(runtime).record_generation_stopped(
                &slot.spec.manifest.id,
                generation,
                next.as_str(),
                None,
            );
        }
        recordings.record(&change);
        drop(recordings);
        self.announce(change);
        next
    }

    /// Records a `/internal/ready` outcome, applying the `degraded` rule of 04 §1
    /// and the `degraded → crashloop` arrow when the process turns out to be gone.
    pub async fn record_ready_probe(&self, module: &str, healthy: bool) {
        let (change, backoff) = {
            let mut slots = self.inner.slots.lock().await;
            let Some(slot) = slots.get_mut(module) else {
                return;
            };
            if !slot.state.is_running() {
                return;
            }
            let previous = slot.state;
            if healthy {
                slot.streak.succeed();
            } else {
                slot.streak.fail();
            }
            let event = if healthy {
                LifecycleEvent::ReadyProbeSucceeded
            } else {
                LifecycleEvent::ReadyProbeFailed
            };
            // A **failed** probe while the module is still inside `03 §2`'s
            // `health.ready_timeout_ms` start-up budget is "not up yet", not "broken".
            // Without this, a module whose boot takes longer than one 2 s probe tick
            // (a Wasm plugin instantiating a Wasmtime store, a catalog opening a
            // database) goes `starting → crashloop` before it ever had a chance to
            // answer — measured against `mt-plugin-runner` while wiring the loop.
            // A successful probe is never suppressed, so a fast module still becomes
            // `ready` on the first tick.
            if !healthy
                && slot.state == ModuleState::Starting
                && !slot.startup_budget_elapsed(self.inner.clock.as_ref())
            {
                return;
            }
            let Ok(next) = transition(previous, &event, &slot.streak) else {
                return;
            };
            slot.state = next;
            let change = (next != previous).then(|| StateChange {
                module: module.to_string(),
                from: previous,
                to: next,
                generation: slot.generation,
                error: (!healthy).then(|| {
                    format!(
                        "/internal/ready failed {} times in a row",
                        slot.streak.failures()
                    )
                }),
            });
            let backoff = (next == ModuleState::Crashloop)
                .then(|| backoff_for(slot.consecutive_failures.max(1)));
            (change, backoff)
        };
        if let Some(change) = change {
            let recordings = self.inner.recordings.lock().await;
            recordings.record(&change);
            drop(recordings);
            self.announce(change);
        }
        if let Some(delay) = backoff {
            self.schedule_restart(module.to_string(), delay);
        }
    }

    /// Records a process exit, moving to `crashloop`/`disabled` and scheduling the
    /// backoff restart (`04 §1`: 退避重启 1s…30s).
    ///
    /// This is what a real kill test drives: the wait loop calls it, and the delay
    /// is [`crate::lifecycle::backoff_for`] of the consecutive failure count.
    pub async fn record_exit(&self, module: &str, code: Option<i32>) {
        let delay = {
            let mut slots = self.inner.slots.lock().await;
            let Some(slot) = slots.get_mut(module) else {
                return;
            };
            slot.process = None;
            let previous = slot.state;
            // A clean exit during a drain is a normal stop, not a crash.
            if matches!(previous, ModuleState::Draining)
                || code == Some(0) && previous == ModuleState::Stopped
            {
                slot.state = ModuleState::Stopped;
                slot.streak.reset();
                (None, previous)
            } else {
                let now = self.inner.clock.now();
                slot.failures.record(now);
                slot.consecutive_failures = slot.consecutive_failures.saturating_add(1);
                let error = Some(match code {
                    Some(code) => format!("process exited with status {code}"),
                    None => "process was killed by a signal".to_string(),
                });
                slot.last_error = error.clone();
                let delay = backoff_for(slot.consecutive_failures);
                (Some((delay, error)), previous)
            }
        };
        match delay {
            (None, previous) => {
                let mut slots = self.inner.slots.lock().await;
                let Some(slot) = slots.get_mut(module) else {
                    return;
                };
                let change = StateChange {
                    module: module.to_string(),
                    from: previous,
                    to: ModuleState::Stopped,
                    generation: slot.generation,
                    error: None,
                };
                let recordings = self.inner.recordings.lock().await;
                if let Some(runtime) = recordings.runtime() {
                    let _ = lock(runtime).record_generation_stopped(
                        module,
                        slot.generation,
                        ModuleState::Stopped.as_str(),
                        code,
                    );
                }
                recordings.record(&change);
                drop(recordings);
                self.announce(change);
            }
            (Some((delay, error)), previous) => {
                let next = {
                    let mut slots = self.inner.slots.lock().await;
                    let Some(slot) = slots.get_mut(module) else {
                        return;
                    };
                    self.escalate_or_crashloop(slot, previous, error).await
                };
                // `04 §1` schedules a retry for `crashloop` and for nothing else: a
                // `disabled` module has to stay down until an operator enables it,
                // which is what `ModuleState::needs_operator` promises the UI. The
                // pre-fix code scheduled unconditionally, so the retry timer was the
                // only thing keeping `disabled` from being the resting state.
                if next == ModuleState::Crashloop {
                    self.schedule_restart(module.to_string(), delay);
                }
            }
        }
    }

    /// Waits `delay` and then retries `module`, which is `04 §1`'s
    /// "退避重启：间隔依次为 1s、2s、4s、8s、16s、30s（上限）".
    ///
    /// The restart runs on a task of its own so a caller (`record_exit`, a kill
    /// test) is not blocked for up to 30 seconds. The handle is cloned because
    /// `tokio::spawn` needs `'static`; the clone shares the same state.
    ///
    /// It sends [`Command::Retry`], **not** [`Command::Enable`]. That is the whole of
    /// the `disabled` guarantee: a retry that arrived at a module the breaker has
    /// since shut down is refused (`disabled` has no `backoff_elapsed` arrow), and
    /// even if it had one it would not clear the failure window. An operator
    /// `POST /api/modules/{id}/enable` is the only way back.
    fn schedule_restart(&self, module: String, delay: Duration) {
        let supervisor = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            match supervisor.apply_command(Command::Retry { module }).await {
                // The refusals are the interesting ones: `disabled` refuses the
                // retry by design, and an unknown module (a slot removed while the
                // timer was pending) is nothing to log.
                Err(SupervisorError::RefusedTransition { .. })
                | Err(SupervisorError::State { .. })
                | Ok(_) => {}
                Err(SupervisorError::Spawn { module, detail }) => {
                    // The retry itself will have moved the slot to `crashloop` and
                    // scheduled the next timer; nothing else to do here.
                    eprintln!("host: retry of `{module}` failed to spawn: {detail}");
                }
            }
        });
    }

    /// Stops every module for good: the gateway first, so that nothing new arrives, and
    /// `storaged` last, so that the others can still save.
    pub async fn shutdown(&self) {
        self.inner.closing.store(true, Ordering::SeqCst);
        let deadline = Instant::now() + SHUTDOWN_LIMIT;
        self.stop_within("gateway", GATEWAY_GRACE).await;
        let others: Vec<String> = {
            let slots = self.inner.slots.lock().await;
            slots
                .keys()
                .filter(|id| *id != "storaged")
                .cloned()
                .collect()
        };
        futures_util::future::join_all(others.iter().map(|id| self.stop(id))).await;
        let rest = deadline.saturating_duration_since(Instant::now());
        self.stop_within("storaged", rest).await;
    }

    /// Moves one module through `draining → stopped`, terminating its process group.
    pub async fn stop(&self, module: &str) {
        self.stop_within(module, DRAIN_KILL_GRACE).await;
    }

    async fn stop_within(&self, module: &str, grace: Duration) {
        let process = {
            let mut slots = self.inner.slots.lock().await;
            let Some(slot) = slots.get_mut(module) else {
                return;
            };
            if !slot.state.is_running() {
                return;
            }
            let previous = slot.state;
            let generation = slot.generation;
            slot.state = ModuleState::Draining;
            let change = StateChange {
                module: module.to_string(),
                from: previous,
                to: ModuleState::Draining,
                generation,
                error: None,
            };
            {
                let recordings = self.inner.recordings.lock().await;
                recordings.record(&change);
            }
            self.announce(change);
            slot.process.take()
        };
        let code = match process {
            Some(mut process) => {
                process.terminate(grace).await;
                None
            }
            None => None,
        };
        let mut slots = self.inner.slots.lock().await;
        let Some(slot) = slots.get_mut(module) else {
            return;
        };
        let previous = slot.state;
        slot.state = ModuleState::Stopped;
        slot.streak.reset();
        slot.consecutive_failures = 0;
        let change = StateChange {
            module: module.to_string(),
            from: previous,
            to: ModuleState::Stopped,
            generation: slot.generation,
            error: None,
        };
        let recordings = self.inner.recordings.lock().await;
        if let Some(runtime) = recordings.runtime() {
            let _ = lock(runtime).record_generation_stopped(
                module,
                slot.generation,
                ModuleState::Stopped.as_str(),
                code,
            );
        }
        recordings.record(&change);
        self.announce(change);
    }
}

/// Spawns one child with `03 §3.1`'s environment, in its own process group, with
/// stdout/stderr piped so the supervisor can aggregate them.
fn spawn_process(plan: &SpawnPlan) -> std::io::Result<ModuleProcess> {
    let mut command = tokio::process::Command::new(&plan.program);
    command
        .args(&plan.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(false);
    if let Some(cwd) = &plan.cwd {
        command.current_dir(cwd);
    }
    for key in &plan.env_remove {
        command.env_remove(key);
    }
    for (key, value) in &plan.env {
        command.env(key, value);
    }
    #[cfg(unix)]
    {
        // The same `setpgid(0, 0)` that `mt_proc::spawn_with` performs, so
        // `SIGTERM` can reach the module's own children (`04 §1`).
        command.process_group(0);
    }
    let child = command.spawn()?;
    let group = child.id();
    Ok(ModuleProcess {
        module: plan
            .env
            .iter()
            .find(|(key, _)| key == "MT_MODULE_ID")
            .map(|(_, value)| value.clone())
            .unwrap_or_default(),
        generation: plan
            .env
            .iter()
            .find(|(key, _)| key == "MT_GEN")
            .and_then(|(_, value)| value.parse().ok())
            .unwrap_or_default(),
        child,
        group,
        started_at: Instant::now(),
    })
}

/// Reads a child's stdout/stderr into the aggregated log until it closes.
///
/// Spawned as a task per stream so a module that writes a lot cannot block its own
/// progress on a full pipe, and so the supervisor's accept loop stays responsive.
pub fn forward_output(
    mut process: tokio::process::Child,
    module: String,
    generation: u64,
    log: Arc<std::sync::Mutex<LogFile>>,
) -> (tokio::task::JoinHandle<()>, tokio::task::JoinHandle<()>) {
    let stdout = process.stdout.take();
    let stderr = process.stderr.take();
    let out_task = tokio::spawn({
        let module = module.clone();
        let log = Arc::clone(&log);
        async move {
            if let Some(pipe) = stdout {
                forward_stream(pipe, module, generation, ChildStream::Stdout, log).await;
            }
        }
    });
    let err_task = tokio::spawn({
        let module = module.clone();
        let log = Arc::clone(&log);
        async move {
            if let Some(pipe) = stderr {
                forward_stream(pipe, module, generation, ChildStream::Stderr, log).await;
            }
        }
    });
    (out_task, err_task)
}

async fn forward_stream<R: tokio::io::AsyncRead + Unpin>(
    pipe: R,
    module: String,
    generation: u64,
    stream: ChildStream,
    log: Arc<std::sync::Mutex<LogFile>>,
) {
    let mut lines = BufReader::new(pipe).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let (level, message) = split_level(&line);
        let rendered = format_child_line(
            &format_asctime(now_unix(), 0),
            &ChildLine {
                source: format!("{module}@{generation}"),
                stream,
                level,
                message,
            },
        );
        let Ok(mut log) = log.lock() else {
            return;
        };
        if let Err(error) = log.write_line(&rendered) {
            // A dead log file must not stop the module: drop the line and stop
            // reading, the module keeps running.
            eprintln!("host: cannot write the aggregated log: {error}");
            return;
        }
    }
}

/// Splits a child's `[LEVEL] text` prefix, if it has one.
///
/// `MT_LOG_FORMAT=json` (03 §3.1) makes a well-behaved module emit JSON lines with a
/// `level` field; both shapes are handled, because a module that logs a plain line
/// must still appear in the aggregated file.
fn split_level(line: &str) -> (LogLevel, String) {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(line) {
        if let Some(level) = value.get("level").and_then(|level| level.as_str()) {
            let message = value
                .get("message")
                .or_else(|| value.get("msg"))
                .and_then(|message| message.as_str())
                .unwrap_or(line);
            return (
                LogLevel::parse(level).unwrap_or(LogLevel::Info),
                message.to_string(),
            );
        }
    }
    (LogLevel::Info, line.to_string())
}

/// Unix seconds, from `std::time::SystemTime` (no `chrono` in the graph).
fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default()
}

/// `Mutex::lock` without a `panic!` on poisoning: a poisoned lock means a
/// supervisor task panicked, and a `panic` here would take the whole host down.
fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_level_reads_json_and_plain_lines() {
        let (level, message) = split_level(r#"{"level":"warn","message":"slow"}"#);
        assert_eq!(level, LogLevel::Warning);
        assert_eq!(message, "slow");

        let (level, message) = split_level("plain text");
        assert_eq!(level, LogLevel::Info);
        assert_eq!(message, "plain text");

        let (level, message) = split_level(r#"{"level":"error","msg":"boom"}"#);
        assert_eq!(level, LogLevel::Error);
        assert_eq!(message, "boom");
    }

    #[test]
    fn spawn_plan_sets_the_contract_environment() {
        let spec = ModuleSpec::new(
            sdk_example_manifest(),
            "/opt/mediatree/bin/mod-catalog",
            Policy::Supervised,
        );
        let paths = HostPaths::for_data_dir("/srv/data");
        let root = RootKey::from_bytes([1; 32]);
        let plan = SpawnPlan::for_module(&spec, 4, &paths, &root);
        let env: BTreeMap<&str, &str> = plan
            .env
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        assert_eq!(env["MT_MODULE_ID"], "catalog");
        assert_eq!(env["MT_GEN"], "4");
        assert_eq!(env["MT_SOCKET"], "/run/mediatree/catalog/4.sock");
        assert_eq!(env["MT_HOST_SOCKET"], "/run/mediatree/host/internal.sock");
        assert_eq!(
            env["MT_STORAGED_SOCKET"],
            "/run/mediatree/storaged/internal.sock"
        );
        assert_eq!(env["MT_INTERNAL_TOKEN"], root.token("catalog", 4));
        assert!(!env.contains_key("MT_INTERNAL_ROOT"));
        assert_eq!(env["MT_DATA_DIR"], "/srv/data");
        assert_eq!(env["MT_MEDIA_ROOT"], "/media");
        assert_eq!(env["MT_DB_PATH"], "/srv/data/browser.db");
        assert_eq!(env["MT_RUNTIME_DB_PATH"], "/srv/data/runtime.db");
        assert_eq!(env["MT_LOG_FORMAT"], "json");
        assert_eq!(plan.cwd.as_deref(), Some(Path::new("/opt/mediatree/bin")));
    }

    #[test]
    fn only_storaged_and_gateway_receive_the_root_key() {
        let root = RootKey::from_bytes([1; 32]);
        let paths = HostPaths::for_data_dir("/srv/data");
        let plan = |id: &str, policy| {
            let mut manifest = sdk_example_manifest();
            manifest.id = id.to_string();
            SpawnPlan::for_module(
                &ModuleSpec::new(manifest, "/bin/x", policy),
                1,
                &paths,
                &root,
            )
        };
        let root_of = |plan: SpawnPlan| {
            plan.env
                .into_iter()
                .find(|(key, _)| key == "MT_INTERNAL_ROOT")
                .map(|(_, value)| value)
        };
        for id in ["storaged", "gateway"] {
            let handed = root_of(plan(id, Policy::CoreService));
            assert_eq!(handed.as_deref(), Some(root.to_hex()));
            // A third-party package cannot get it by taking the name.
            assert_eq!(root_of(plan(id, Policy::Supervised)), None);
        }
        assert_eq!(root_of(plan("plugin-runner", Policy::CoreService)), None);
        assert_eq!(root_of(plan("catalog", Policy::Supervised)), None);
    }

    #[test]
    fn secrets_in_the_host_environment_are_withheld_from_modules() {
        let inherited = [
            "PATH",
            "auth_pass",
            "AUTH_USER",
            "TMDB_API_KEY",
            "MT_INTERNAL_ROOT",
        ];
        let names = |module: &str| -> Vec<String> {
            withheld_variables(module, inherited.iter().map(std::ffi::OsString::from))
                .iter()
                .map(|name| name.to_string_lossy().to_string())
                .collect()
        };
        assert_eq!(names("gateway"), ["TMDB_API_KEY", "MT_INTERNAL_ROOT"]);
        assert_eq!(
            names("catalog"),
            ["auth_pass", "AUTH_USER", "TMDB_API_KEY", "MT_INTERNAL_ROOT"]
        );
    }

    #[test]
    fn the_gateway_finds_its_settings_whatever_their_case() {
        let inherited = [
            ("auth_user", "admin"),
            ("Trusted_Proxies", "10.0.0.1"),
            ("PATH", "x"),
        ];
        let inherited = inherited.map(|(name, value)| (name.into(), value.into()));
        assert_eq!(
            gateway_settings(inherited.into_iter()),
            [
                ("AUTH_USER", "admin".to_string()),
                ("TRUSTED_PROXIES", "10.0.0.1".to_string())
            ]
        );
    }

    /// A `module.json` that passes `ModuleManifest::validate`, so `ModuleSpec` is
    /// exercised with a real manifest rather than a hand-built struct.
    fn sdk_example_manifest() -> ModuleManifest {
        use contracts::manifest::{
            Drain, DrainMode, Health, HotSwap, ModuleKind, ModuleRoute, Permissions, Platform,
            Protocol, Resources, StorageSpec,
        };
        ModuleManifest {
            schema: contracts::manifest::MANIFEST_SCHEMA,
            id: "catalog".to_string(),
            kind: ModuleKind::NativeModule,
            version: "1.2.00".to_string(),
            platform: vec![Platform::new("linux-amd64")],
            entry: "bin/mod-catalog".to_string(),
            protocol: Protocol {
                ipc: "http1-uds@1".to_string(),
                contracts: contracts::manifest::CONTRACT_RANGE.to_string(),
                sdk: contracts::manifest::SDK_GENERATION.to_string(),
            },
            provides: vec!["catalog.read@1".to_string()],
            requires: Vec::new(),
            routes: vec![ModuleRoute {
                id: "folders.list".to_string(),
                method: "GET".to_string(),
                path: "/api/folders".to_string(),
                auth: "app".to_string(),
                timeout_ms: 120_000,
                stream: false,
            }],
            events: Default::default(),
            storage: StorageSpec::default(),
            permissions: Permissions::default(),
            config_keys: Vec::new(),
            state_version: 1,
            resources: Resources { rss_soft_mb: 128 },
            health: Health {
                ready_timeout_ms: 10_000,
            },
            drain: Drain {
                mode: DrainMode::Requests,
                timeout_ms: 30_000,
            },
            hot_swap: HotSwap::Allowed,
            files: Vec::new(),
            signature: None,
        }
    }
}
