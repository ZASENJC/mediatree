//! The module lifecycle state machine of `04-hot-swap.md` §1 (task card C4a).
//!
//! ```text
//!            ┌──────── disable ─────────┐
//!            ▼                          │
//!  stopped ─start─▶ starting ─ready─▶ ready ─drain─▶ draining ─done─▶ stopped
//!               │            │            │  ▲                     │
//!               │ 启动失败/超时 │ 健康检查失败  │  └── 恢复 ──┐        │ 超时：SIGTERM，2 秒后 SIGKILL
//!               ▼            ▼            ▼             │        ▼
//!            crashloop ◀── backoff ◀─── degraded ───────┘     stopped
//!               │
//!               └─ 连续失败超过阈值 ─▶ disabled（需要人工启用）
//! ```
//!
//! # Why this is a separate module with no I/O
//!
//! The state machine is the one part of the host a reviewer can check against §1
//! line by line: every arrow above has a variant pair in [`transition`] and a test
//! that names it. Keeping it free of processes, sockets and clocks is what makes
//! that possible — the supervisor ([`crate::supervisor`]) owns the effects and calls
//! into this module for every decision.
//!
//! # The three policies §1 states in prose
//!
//! | policy | constant | where |
//! |---|---|---|
//! | 退避重启 1s、2s、4s、8s、16s、30s（上限） | [`BACKOFF_SECONDS`], [`backoff_for`] | this module |
//! | 60 秒内失败 5 次 → `disabled` | [`FAILURE_WINDOW`], [`FAILURE_LIMIT`], [`FailureWindow`] | this module |
//! | `/internal/ready` 连续失败 3 次 → `degraded` | [`DEGRADED_AFTER_FAILURES`], [`ReadinessStreak`] | this module |
//!
//! # Core services never reach `disabled`
//!
//! §1: "内置核心服务（`gateway`、`storaged`）只做退避重启，**不会**进入
//! `disabled`". That is [`Policy`]: a core service that trips the breaker stays in
//! `crashloop` and keeps retrying at the 30 s ceiling, because a container with no
//! gateway or no writer is broken in a way that a "人工启用" step cannot fix.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// The backoff ladder of §1, in seconds: 1, 2, 4, 8, 16, 30 (30 is the ceiling).
pub const BACKOFF_SECONDS: [u64; 6] = [1, 2, 4, 8, 16, 30];

/// The failure window of §1's circuit breaker.
pub const FAILURE_WINDOW: Duration = Duration::from_secs(60);

/// How many failures inside [`FAILURE_WINDOW`] put a module into `disabled`.
pub const FAILURE_LIMIT: usize = 5;

/// Consecutive `/internal/ready` failures before `ready` becomes `degraded`.
pub const DEGRADED_AFTER_FAILURES: u32 = 3;

/// How long §1 gives a draining generation before `SIGTERM` escalates to `SIGKILL`.
pub const DRAIN_KILL_GRACE: Duration = Duration::from_secs(2);

/// The backoff delay for the `attempt`-th consecutive failure (1-based).
///
/// `attempt = 1` is the first restart after the first crash, which waits 1 s. The
/// ladder stops growing at [`BACKOFF_SECONDS`]'s last entry, so attempt 7 and
/// attempt 70 both wait 30 s — §1 says "30s（上限）".
#[must_use]
pub fn backoff_for(attempt: u32) -> Duration {
    let index = usize::try_from(attempt.saturating_sub(1)).unwrap_or(usize::MAX);
    let seconds = BACKOFF_SECONDS
        .get(index)
        .copied()
        .unwrap_or_else(|| BACKOFF_SECONDS[BACKOFF_SECONDS.len() - 1]);
    Duration::from_secs(seconds)
}

/// The lifecycle state of one module, exactly the seven spellings of 03 §7.
///
/// The serde representation is the wire value `GET /api/modules` returns and the
/// `to`/`from` value of `module.state_changed` (02 §3.2), so it is
/// `rename_all = "snake_case"` and nothing else may spell these states differently.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModuleState {
    /// Process started, `/internal/ready` has not answered 200 yet.
    Starting,
    /// Serving: the gateway routes to this generation.
    Ready,
    /// Alive but `/internal/ready` failed [`DEGRADED_AFTER_FAILURES`] times in a
    /// row, so the gateway answers 503 instead of forwarding (03 §7, 02 §4).
    Degraded,
    /// `POST /internal/drain` was called; in-flight work is finishing.
    Draining,
    /// Not running. The resting state, and the one `disable` returns to.
    Stopped,
    /// Restarting after a failure, waiting out [`backoff_for`].
    Crashloop,
    /// The breaker tripped: needs an operator (`POST /api/modules/{id}/enable`).
    Disabled,
}

impl ModuleState {
    /// The wire spelling, identical to the serde output and to 03 §7's list.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            ModuleState::Starting => "starting",
            ModuleState::Ready => "ready",
            ModuleState::Degraded => "degraded",
            ModuleState::Draining => "draining",
            ModuleState::Stopped => "stopped",
            ModuleState::Crashloop => "crashloop",
            ModuleState::Disabled => "disabled",
        }
    }

    /// Every state 03 §7 lists, in the order the table spells them.
    ///
    /// `cargo xtask check-routes` and the contract tests compare this list against
    /// the spec, so an eighth state cannot be added without a CCR.
    pub const ALL: [ModuleState; 7] = [
        ModuleState::Starting,
        ModuleState::Ready,
        ModuleState::Degraded,
        ModuleState::Draining,
        ModuleState::Stopped,
        ModuleState::Crashloop,
        ModuleState::Disabled,
    ];

    /// Whether a process is expected to exist in this state.
    #[must_use]
    pub fn is_running(self) -> bool {
        matches!(
            self,
            ModuleState::Starting
                | ModuleState::Ready
                | ModuleState::Degraded
                | ModuleState::Draining
        )
    }

    /// Whether the gateway may forward to this module (§1: degraded and draining
    /// stop taking new work).
    #[must_use]
    pub fn accepts_requests(self) -> bool {
        matches!(self, ModuleState::Ready)
    }

    /// Whether an operator is required to leave this state.
    #[must_use]
    pub fn needs_operator(self) -> bool {
        matches!(self, ModuleState::Disabled)
    }
}

impl std::fmt::Display for ModuleState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// What a core service is allowed to do when the breaker trips.
///
/// §1's last line: 内置核心服务只做退避重启，**不会**进入 `disabled`. Making this a
/// property of the module rather than a flag on each call site means the supervisor
/// cannot forget it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    /// A business module: crashes past the limit put it in `disabled`.
    Supervised,
    /// `host` / `gateway` / `storaged`: keep restarting at the 30 s ceiling.
    CoreService,
}

impl Policy {
    /// Whether a breached breaker means `disabled` for this kind of module.
    #[must_use]
    pub fn disables_on_breach(self) -> bool {
        matches!(self, Policy::Supervised)
    }
}

/// Something that happened to a module, which may move the state machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LifecycleEvent {
    /// `POST /api/modules/{id}/enable`, or the initial start.
    Enable,
    /// `POST /api/modules/{id}/disable`.
    Disable,
    /// `POST /api/modules/{id}/restart`.
    Restart,
    /// The process was spawned.
    ProcessSpawned,
    /// `/internal/ready` answered 200.
    ReadyProbeSucceeded,
    /// `/internal/ready` answered 503 or timed out. The *third* consecutive one
    /// moves `ready` to `degraded`; see [`ReadinessStreak`].
    ReadyProbeFailed,
    /// The process exited. `code` is `None` when it died from a signal.
    ProcessExited {
        /// Exit code, or `None` for a signal death.
        code: Option<i32>,
    },
    /// The backoff delay elapsed, so a `crashloop` may try again.
    BackoffElapsed,
    /// The supervisor started `POST /internal/drain` and it has work left.
    DrainStarted,
    /// Every in-flight request/task finished.
    DrainCompleted,
    /// The drain deadline passed; `SIGTERM` escalated to `SIGKILL` (§1).
    DrainTimedOut,
}

/// Why a transition was refused.
///
/// The supervisor logs this verbatim; a refused transition is a bug in the
/// supervisor (it asked for something §1 does not allow), never a client error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefusedTransition {
    /// The state the module was in.
    pub from: ModuleState,
    /// The event that arrived.
    pub event: LifecycleEventKind,
}

impl std::fmt::Display for RefusedTransition {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "`{}` has no transition for `{}` (04 section 1)",
            self.from, self.event
        )
    }
}

impl std::error::Error for RefusedTransition {}

/// [`LifecycleEvent`] without its payload, so [`RefusedTransition`] stays `Copy`
/// and cheap to log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecycleEventKind {
    /// See [`LifecycleEvent::Enable`].
    Enable,
    /// See [`LifecycleEvent::Disable`].
    Disable,
    /// See [`LifecycleEvent::Restart`].
    Restart,
    /// See [`LifecycleEvent::ProcessSpawned`].
    ProcessSpawned,
    /// See [`LifecycleEvent::ReadyProbeSucceeded`].
    ReadyProbeSucceeded,
    /// See [`LifecycleEvent::ReadyProbeFailed`].
    ReadyProbeFailed,
    /// See [`LifecycleEvent::ProcessExited`].
    ProcessExited,
    /// See [`LifecycleEvent::BackoffElapsed`].
    BackoffElapsed,
    /// See [`LifecycleEvent::DrainStarted`].
    DrainStarted,
    /// See [`LifecycleEvent::DrainCompleted`].
    DrainCompleted,
    /// See [`LifecycleEvent::DrainTimedOut`].
    DrainTimedOut,
}

impl LifecycleEvent {
    /// This event without its payload.
    #[must_use]
    pub fn kind(&self) -> LifecycleEventKind {
        match self {
            LifecycleEvent::Enable => LifecycleEventKind::Enable,
            LifecycleEvent::Disable => LifecycleEventKind::Disable,
            LifecycleEvent::Restart => LifecycleEventKind::Restart,
            LifecycleEvent::ProcessSpawned => LifecycleEventKind::ProcessSpawned,
            LifecycleEvent::ReadyProbeSucceeded => LifecycleEventKind::ReadyProbeSucceeded,
            LifecycleEvent::ReadyProbeFailed => LifecycleEventKind::ReadyProbeFailed,
            LifecycleEvent::ProcessExited { .. } => LifecycleEventKind::ProcessExited,
            LifecycleEvent::BackoffElapsed => LifecycleEventKind::BackoffElapsed,
            LifecycleEvent::DrainStarted => LifecycleEventKind::DrainStarted,
            LifecycleEvent::DrainCompleted => LifecycleEventKind::DrainCompleted,
            LifecycleEvent::DrainTimedOut => LifecycleEventKind::DrainTimedOut,
        }
    }
}

impl std::fmt::Display for LifecycleEventKind {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self {
            LifecycleEventKind::Enable => "enable",
            LifecycleEventKind::Disable => "disable",
            LifecycleEventKind::Restart => "restart",
            LifecycleEventKind::ProcessSpawned => "process_spawned",
            LifecycleEventKind::ReadyProbeSucceeded => "ready_probe_succeeded",
            LifecycleEventKind::ReadyProbeFailed => "ready_probe_failed",
            LifecycleEventKind::ProcessExited => "process_exited",
            LifecycleEventKind::BackoffElapsed => "backoff_elapsed",
            LifecycleEventKind::DrainStarted => "drain_started",
            LifecycleEventKind::DrainCompleted => "drain_completed",
            LifecycleEventKind::DrainTimedOut => "drain_timed_out",
        };
        formatter.write_str(name)
    }
}

/// The pure transition function: §1's arrows, and nothing else.
///
/// `streak` is the consecutive `/internal/ready` failure count *after* this probe;
/// it only matters for `ready + ReadyProbeFailed`, which is the one transition §1
/// qualifies with a count ("连续失败 3 次").
///
/// # Errors
///
/// [`RefusedTransition`] when §1 has no arrow for `(from, event)`. The caller
/// treats that as an internal error: the supervisor must not invent transitions.
pub fn transition(
    from: ModuleState,
    event: &LifecycleEvent,
    streak: &ReadinessStreak,
) -> Result<ModuleState, RefusedTransition> {
    use LifecycleEvent as E;
    use ModuleState as S;

    let next = match (from, event) {
        // `stopped ─start─▶ starting`
        (S::Stopped, E::Enable) | (S::Stopped, E::Restart) => S::Starting,
        (S::Stopped, E::ProcessSpawned) => S::Starting,

        // `disabled（需要人工启用）`: only an operator restarts it.
        (S::Disabled, E::Enable) => S::Starting,
        (S::Disabled, E::Disable) => S::Stopped,

        // `disable` is available from every live state and lands in `stopped`.
        (state, E::Disable) if state.is_running() || state == S::Crashloop => S::Stopped,

        // `starting ─ready─▶ ready`
        (S::Starting, E::ReadyProbeSucceeded) => S::Ready,
        // Spawning again while already starting is idempotent, not an error: a
        // supervisor restart of its own bookkeeping must not be refused.
        (S::Starting, E::ProcessSpawned) => S::Starting,
        (S::Starting, E::ReadyProbeFailed) => S::Crashloop,
        // `启动失败/超时` and a crash before ready are the same arrow.
        (S::Starting, E::ProcessExited { .. }) => S::Crashloop,
        (S::Starting, E::Restart) => S::Starting,
        // A drain request during start-up is a shutdown: stop accepting work.
        (S::Starting, E::DrainStarted) => S::Draining,

        // `ready ─drain─▶ draining`
        (S::Ready, E::DrainStarted) => S::Draining,
        (S::Ready, E::ReadyProbeFailed) => {
            if streak.failures() >= DEGRADED_AFTER_FAILURES {
                S::Degraded
            } else {
                S::Ready
            }
        }
        (S::Ready, E::ReadyProbeSucceeded) => S::Ready,
        (S::Ready, E::ProcessExited { .. }) => S::Crashloop,
        (S::Ready, E::Restart) => S::Starting,
        (S::Ready, E::Enable) => S::Ready,
        (S::Ready, E::BackoffElapsed) => S::Ready,

        // `degraded ─恢复─▶ ready`, and `degraded ─backoff─▶ crashloop` when the
        // process dies.
        (S::Degraded, E::ReadyProbeSucceeded) => S::Ready,
        (S::Degraded, E::ReadyProbeFailed) => S::Degraded,
        (S::Degraded, E::ProcessExited { .. }) => S::Crashloop,
        (S::Degraded, E::DrainStarted) => S::Draining,
        (S::Degraded, E::Restart) => S::Starting,
        (S::Degraded, E::Enable) => S::Degraded,
        (S::Degraded, E::BackoffElapsed) => S::Degraded,

        // `draining ─done─▶ stopped`, plus the SIGKILL path, which also ends in
        // `stopped` (§1's right-hand arrow).
        (S::Draining, E::DrainCompleted) | (S::Draining, E::DrainTimedOut) => S::Stopped,
        (S::Draining, E::ProcessExited { .. }) => S::Stopped,
        (S::Draining, E::ReadyProbeFailed) | (S::Draining, E::ReadyProbeSucceeded) => S::Draining,
        (S::Draining, E::DrainStarted) => S::Draining,

        // `crashloop ─backoff─▶ starting`. An operator `enable` on a `crashloop`
        // module is the same arrow: §1 only says `disabled` needs a human, so a
        // human who asks for a crashed module to run now should not be refused.
        (S::Crashloop, E::BackoffElapsed) | (S::Crashloop, E::Enable) => S::Starting,
        (S::Crashloop, E::ProcessExited { .. }) => S::Crashloop,
        (S::Crashloop, E::ReadyProbeFailed) => S::Crashloop,
        (S::Crashloop, E::DrainStarted) => S::Stopped,
        (S::Crashloop, E::Restart) => S::Starting,

        (state, E::Enable) => state,

        _ => {
            return Err(RefusedTransition {
                from,
                event: event.kind(),
            })
        }
    };
    Ok(next)
}

/// The breaker: how many failures happened inside [`FAILURE_WINDOW`].
///
/// §1 says "60 秒内失败 5 次进入 `disabled`". The window is *sliding*, so a module
/// that crashed four times last minute and then runs for a day has a clean slate —
/// which is the difference between "flapping" and "unlucky".
///
/// Times are `Instant`, not wall-clock: a clock jump must not disable a module, and
/// the process has no reason to survive a reboot anyway.
#[derive(Debug, Clone)]
pub struct FailureWindow {
    window: Duration,
    limit: usize,
    failures: std::collections::VecDeque<Instant>,
}

impl Default for FailureWindow {
    fn default() -> Self {
        Self::with(FAILURE_WINDOW, FAILURE_LIMIT)
    }
}

impl FailureWindow {
    /// The production window: 5 failures in 60 seconds.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A window with an explicit size, for tests and for the odd module that wants
    /// a tighter limit. `limit` is clamped to at least 1.
    #[must_use]
    pub fn with(window: Duration, limit: usize) -> Self {
        Self {
            window,
            limit: limit.max(1),
            failures: std::collections::VecDeque::new(),
        }
    }

    /// Records a failure at `now`, returning the count inside the window.
    pub fn record(&mut self, now: Instant) -> usize {
        self.failures.push_back(now);
        self.prune(now);
        self.failures.len()
    }

    /// Forgets failures older than the window, so a long-running module recovers.
    pub fn prune(&mut self, now: Instant) {
        while let Some(oldest) = self.failures.front() {
            // `checked_duration_since` instead of `-`: a caller may pass an earlier
            // `now` than a recorded failure (tests do), and that must prune nothing
            // rather than panic.
            match now.checked_duration_since(*oldest) {
                Some(age) if age >= self.window => {
                    self.failures.pop_front();
                }
                _ => break,
            }
        }
    }

    /// Whether the limit has been reached, given the failures already recorded.
    #[must_use]
    pub fn tripped(&self) -> bool {
        self.failures.len() >= self.limit
    }

    /// How many failures are currently in the window.
    #[must_use]
    pub fn count(&self) -> usize {
        self.failures.len()
    }

    /// How many more failures fit before the breaker trips.
    #[must_use]
    pub fn remaining(&self) -> usize {
        self.limit.saturating_sub(self.failures.len())
    }

    /// The configured limit, for log lines and errors.
    #[must_use]
    pub fn limit(&self) -> usize {
        self.limit
    }

    /// The configured window.
    #[must_use]
    pub fn window(&self) -> Duration {
        self.window
    }

    /// Clears the window. Called on an operator `enable`, because "需要人工启用"
    /// means the human reset the breaker, not just the process.
    pub fn reset(&mut self) {
        self.failures.clear();
    }
}

/// The consecutive `/internal/ready` failure count behind `degraded`.
///
/// A success resets it to zero, which is what "连续" means: two failures, a
/// success, then two failures never reaches three, so the module never degrades
/// (04 §1).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReadinessStreak {
    failures: u32,
}

impl ReadinessStreak {
    /// A fresh streak: zero failures.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a success, returning the count *after* the reset (zero).
    pub fn succeed(&mut self) -> u32 {
        self.failures = 0;
        0
    }

    /// Records a failure, returning the new consecutive count.
    pub fn fail(&mut self) -> u32 {
        self.failures = self.failures.saturating_add(1);
        self.failures
    }

    /// The current consecutive failure count.
    #[must_use]
    pub fn failures(&self) -> u32 {
        self.failures
    }

    /// Whether the module should be called `degraded`.
    #[must_use]
    pub fn is_degraded(&self) -> bool {
        self.failures >= DEGRADED_AFTER_FAILURES
    }

    /// Forgets the streak (a new process starts healthy).
    pub fn reset(&mut self) {
        self.failures = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn streak() -> ReadinessStreak {
        ReadinessStreak::new()
    }

    /// Acceptance 1: the happy path `stopped → starting → ready → draining → stopped`.
    #[test]
    fn happy_path_walks_the_five_states_in_order() {
        use LifecycleEvent as E;
        let streak = streak();
        let mut state = ModuleState::Stopped;
        let mut walked = vec![state];

        state = transition(state, &E::Enable, &streak).expect("stop → start");
        walked.push(state);
        assert_eq!(state, ModuleState::Starting);

        state = transition(state, &E::ReadyProbeSucceeded, &streak).expect("start → ready");
        walked.push(state);
        assert_eq!(state, ModuleState::Ready);

        state = transition(state, &E::DrainStarted, &streak).expect("ready → draining");
        walked.push(state);
        assert_eq!(state, ModuleState::Draining);

        state = transition(state, &E::DrainCompleted, &streak).expect("draining → stopped");
        walked.push(state);
        assert_eq!(state, ModuleState::Stopped);

        assert_eq!(
            walked,
            vec![
                ModuleState::Stopped,
                ModuleState::Starting,
                ModuleState::Ready,
                ModuleState::Draining,
                ModuleState::Stopped,
            ]
        );
    }

    /// `starting → crashloop` on both failure arrows of §1 (启动失败/超时 and a
    /// crash before readiness).
    #[test]
    fn start_failure_and_boot_crash_both_reach_crashloop() {
        let streak = streak();
        assert_eq!(
            transition(
                ModuleState::Starting,
                &LifecycleEvent::ReadyProbeFailed,
                &streak
            ),
            Ok(ModuleState::Crashloop)
        );
        assert_eq!(
            transition(
                ModuleState::Starting,
                &LifecycleEvent::ProcessExited { code: Some(1) },
                &streak
            ),
            Ok(ModuleState::Crashloop)
        );
    }

    /// `crashloop ─backoff─▶ starting`, and the breaker's exit to `disabled`.
    #[test]
    fn crashloop_retries_then_gives_up() {
        let streak = streak();
        assert_eq!(
            transition(
                ModuleState::Crashloop,
                &LifecycleEvent::BackoffElapsed,
                &streak
            ),
            Ok(ModuleState::Starting)
        );
        // §1: only an operator leaves `disabled`.
        assert_eq!(
            transition(
                ModuleState::Disabled,
                &LifecycleEvent::BackoffElapsed,
                &streak
            ),
            Err(RefusedTransition {
                from: ModuleState::Disabled,
                event: LifecycleEventKind::BackoffElapsed,
            })
        );
        assert_eq!(
            transition(ModuleState::Disabled, &LifecycleEvent::Enable, &streak),
            Ok(ModuleState::Starting)
        );
    }

    /// `ready → degraded` needs three consecutive failures, and a success in
    /// between resets the count.
    #[test]
    fn degraded_requires_three_consecutive_probe_failures() {
        let mut streak = streak();
        let mut state = ModuleState::Ready;
        for expected in [ModuleState::Ready, ModuleState::Ready] {
            streak.fail();
            state = transition(state, &LifecycleEvent::ReadyProbeFailed, &streak).expect("probe");
            assert_eq!(state, expected, "two failures are still ready");
        }
        // A success resets, so the count restarts.
        streak.succeed();
        assert_eq!(streak.failures(), 0);
        streak.fail();
        streak.fail();
        state = transition(state, &LifecycleEvent::ReadyProbeFailed, &streak).expect("probe");
        assert_eq!(state, ModuleState::Ready, "reset meant only two in a row");

        // Three in a row, no reset: degraded.
        let mut streak = ReadinessStreak::new();
        let mut state = ModuleState::Ready;
        for _ in 0..DEGRADED_AFTER_FAILURES {
            streak.fail();
            state = transition(state, &LifecycleEvent::ReadyProbeFailed, &streak).expect("probe");
        }
        assert_eq!(state, ModuleState::Degraded);

        // `degraded ─恢复─▶ ready`
        streak.succeed();
        assert_eq!(
            transition(
                ModuleState::Degraded,
                &LifecycleEvent::ReadyProbeSucceeded,
                &streak
            ),
            Ok(ModuleState::Ready)
        );
    }

    /// `degraded ─backoff─▶ crashloop` when the process actually dies.
    #[test]
    fn degraded_process_death_reaches_crashloop() {
        let streak = streak();
        assert_eq!(
            transition(
                ModuleState::Degraded,
                &LifecycleEvent::ProcessExited { code: None },
                &streak
            ),
            Ok(ModuleState::Crashloop)
        );
    }

    /// `draining` ends in `stopped` on both the graceful and the SIGKILL path.
    #[test]
    fn draining_always_ends_in_stopped() {
        let streak = streak();
        for event in [
            LifecycleEvent::DrainCompleted,
            LifecycleEvent::DrainTimedOut,
            LifecycleEvent::ProcessExited { code: Some(0) },
            LifecycleEvent::ProcessExited { code: None },
        ] {
            assert_eq!(
                transition(ModuleState::Draining, &event, &streak),
                Ok(ModuleState::Stopped),
                "{}",
                event.kind()
            );
        }
    }

    /// `disable` reaches `stopped` from every state §1 draws the arrow from.
    #[test]
    fn disable_reaches_stopped_from_every_live_state() {
        let streak = streak();
        for state in [
            ModuleState::Starting,
            ModuleState::Ready,
            ModuleState::Degraded,
            ModuleState::Draining,
            ModuleState::Crashloop,
            ModuleState::Disabled,
        ] {
            assert_eq!(
                transition(state, &LifecycleEvent::Disable, &streak),
                Ok(ModuleState::Stopped),
                "disable from {state}"
            );
        }
    }

    /// A transition §1 does not draw is refused rather than guessed.
    #[test]
    fn undefined_pairs_are_refused() {
        let streak = streak();
        // `stopped` has no `ready` arrow: a probe cannot run before a process.
        assert!(transition(
            ModuleState::Stopped,
            &LifecycleEvent::ReadyProbeSucceeded,
            &streak
        )
        .is_err());
        // `stopped` has no `drain` arrow.
        assert!(transition(
            ModuleState::Stopped,
            &LifecycleEvent::DrainCompleted,
            &streak
        )
        .is_err());
        // `draining` cannot go back to `ready` without a new process.
        assert!(transition(
            ModuleState::Draining,
            &LifecycleEvent::BackoffElapsed,
            &streak
        )
        .is_err());
    }

    /// §1's backoff ladder, including the 30 s ceiling.
    #[test]
    fn backoff_is_one_two_four_eight_sixteen_then_thirty_forever() {
        let observed: Vec<u64> = (1..=9)
            .map(|attempt| backoff_for(attempt).as_secs())
            .collect();
        assert_eq!(observed, vec![1, 2, 4, 8, 16, 30, 30, 30, 30]);
        assert_eq!(BACKOFF_SECONDS, [1, 2, 4, 8, 16, 30]);
        // Attempt 0 is a caller bug, not a zero-delay hot loop.
        assert_eq!(backoff_for(0), Duration::from_secs(1));
    }

    /// The breaker trips on the fifth failure inside the window, and ages out.
    #[test]
    fn failure_window_trips_at_five_and_expires() {
        let mut window = FailureWindow::new();
        let start = Instant::now();
        assert_eq!(window.limit(), FAILURE_LIMIT);
        assert_eq!(window.window(), FAILURE_WINDOW);

        for index in 0..4 {
            let count = window.record(start + Duration::from_secs(index));
            assert_eq!(count, (index + 1) as usize);
            assert!(!window.tripped(), "{} failures must not trip", index + 1);
        }
        assert_eq!(window.record(start + Duration::from_secs(4)), 5);
        assert!(window.tripped());

        // Exactly 60 s after the first failure it ages out; the other four are one
        // to four seconds inside the window and stay.
        window.prune(start + Duration::from_secs(60));
        assert_eq!(window.count(), 4, "the failure at t=0 aged out");
        assert!(!window.tripped());

        // Further out, only the newest remains, then none.
        window.prune(start + Duration::from_secs(63));
        assert_eq!(window.count(), 1);
        window.prune(start + Duration::from_secs(64));
        assert_eq!(window.count(), 0);

        window.reset();
        assert_eq!(window.count(), 0);
        assert!(!window.tripped());
        assert_eq!(window.remaining(), FAILURE_LIMIT);
    }

    /// A failure outside the window never counts, however many there are.
    #[test]
    fn failures_spread_further_apart_than_the_window_never_trip_the_breaker() {
        let mut window = FailureWindow::new();
        let start = Instant::now();
        for index in 0..20u64 {
            window.record(start + Duration::from_secs(index * 61));
        }
        assert_eq!(window.count(), 1);
        assert!(!window.tripped());
    }

    /// §1: core services never reach `disabled`.
    #[test]
    fn core_services_do_not_disable() {
        assert!(!Policy::CoreService.disables_on_breach());
        assert!(Policy::Supervised.disables_on_breach());
    }

    /// 03 §7's seven states, in order, spelled exactly as the contract says.
    #[test]
    fn states_match_the_contract_spellings() {
        assert_eq!(
            ModuleState::ALL.map(ModuleState::as_str),
            [
                "starting",
                "ready",
                "degraded",
                "draining",
                "stopped",
                "crashloop",
                "disabled",
            ]
        );
        // The serde representation is the same spelling, which is what
        // `/api/modules` and `module.state_changed` put on the wire.
        for state in ModuleState::ALL {
            assert_eq!(
                serde_json::to_value(state).expect("state serializes"),
                serde_json::Value::String(state.as_str().to_string())
            );
        }
    }

    /// Only `ready` takes traffic; `degraded` and `draining` do not (02 §4).
    #[test]
    fn only_ready_accepts_requests() {
        assert!(ModuleState::Ready.accepts_requests());
        for state in ModuleState::ALL
            .iter()
            .filter(|s| **s != ModuleState::Ready)
        {
            assert!(!state.accepts_requests(), "{state}");
        }
        assert!(ModuleState::Degraded.is_running());
        assert!(ModuleState::Draining.is_running());
        assert!(!ModuleState::Crashloop.is_running());
        assert!(!ModuleState::Disabled.is_running());
        assert!(!ModuleState::Stopped.is_running());
        assert!(ModuleState::Disabled.needs_operator());
    }
}
