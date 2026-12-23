//! The states of a module, and the limits after which it is retried, degraded or given up.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// The pauses before the first, second, … attempt; the last one repeats.
const BACKOFF_SECONDS: [u64; 6] = [1, 2, 4, 8, 16, 30];
/// How far back failures count.
pub const FAILURE_WINDOW: Duration = Duration::from_secs(60);
/// How many of them inside the window mean that a module is given up.
pub const FAILURE_LIMIT: usize = 5;
/// How many failed readiness checks in a row degrade a module.
pub const DEGRADED_AFTER_FAILURES: u32 = 3;
/// How long a module may take to end before it is killed.
pub const DRAIN_KILL_GRACE: Duration = Duration::from_secs(2);

/// The pause after the `attempt`-th failure in a row, counted from 1.
#[must_use]
pub fn backoff_for(attempt: u32) -> Duration {
    let index = usize::try_from(attempt.saturating_sub(1)).unwrap_or(usize::MAX);
    Duration::from_secs(BACKOFF_SECONDS[index.min(BACKOFF_SECONDS.len() - 1)])
}

/// Where a module is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModuleState {
    /// Its process runs but is not ready yet.
    Starting,
    /// It serves requests.
    Ready,
    /// Its process runs but keeps failing the readiness check.
    Degraded,
    /// It is ending.
    Draining,
    /// It has no process, on purpose.
    Stopped,
    /// It failed and is tried again after a pause.
    Crashloop,
    /// It failed too often and waits for somebody to enable it.
    Disabled,
}

impl ModuleState {
    /// The wire spelling.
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

    /// Whether it has a process.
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

    /// Whether new requests may be sent to it.
    #[must_use]
    pub fn accepts_requests(self) -> bool {
        self == ModuleState::Ready
    }

    /// Whether only a person can bring it back.
    #[must_use]
    pub fn needs_operator(self) -> bool {
        self == ModuleState::Disabled
    }
}

impl std::fmt::Display for ModuleState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Whether a module can be given up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    /// Yes, after too many failures.
    Supervised,
    /// No: without the gateway or `storaged` nobody could enable it again.
    CoreService,
}

impl Policy {
    /// Whether too many failures disable the module.
    #[must_use]
    pub fn disables_on_breach(self) -> bool {
        self == Policy::Supervised
    }
}

/// The recent failures of one module.
#[derive(Debug, Clone, Default)]
pub struct FailureWindow {
    failures: VecDeque<Instant>,
}

impl FailureWindow {
    /// No failures yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Counts a failure at `now` and forgets those outside the window.
    pub fn record(&mut self, now: Instant) {
        self.failures.push_back(now);
        while let Some(oldest) = self.failures.front() {
            if now.saturating_duration_since(*oldest) < FAILURE_WINDOW {
                break;
            }
            self.failures.pop_front();
        }
    }

    /// Whether there were too many.
    #[must_use]
    pub fn tripped(&self) -> bool {
        self.failures.len() >= FAILURE_LIMIT
    }

    /// Forgets all of them.
    pub fn reset(&mut self) {
        self.failures.clear();
    }
}

/// Failed readiness checks in a row.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReadinessStreak {
    failures: u32,
}

impl ReadinessStreak {
    /// None yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Counts a failed check.
    pub fn fail(&mut self) {
        self.failures = self.failures.saturating_add(1);
    }

    /// How many there were.
    #[must_use]
    pub fn failures(&self) -> u32 {
        self.failures
    }

    /// Whether they were enough to degrade the module.
    #[must_use]
    pub fn is_degraded(&self) -> bool {
        self.failures >= DEGRADED_AFTER_FAILURES
    }

    /// Starts over after a successful check.
    pub fn reset(&mut self) {
        self.failures = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pauses_grow_up_to_thirty_seconds() {
        let pauses: Vec<u64> = (0..=8).map(|n| backoff_for(n).as_secs()).collect();
        assert_eq!(pauses, [1, 1, 2, 4, 8, 16, 30, 30, 30]);
        assert_eq!(backoff_for(u32::MAX).as_secs(), 30);
    }

    #[test]
    fn only_failures_within_a_minute_add_up() {
        let start = Instant::now();
        let after = |seconds: &[u64]| {
            let mut window = FailureWindow::new();
            for at in seconds {
                window.record(start + Duration::from_secs(*at));
            }
            window.tripped()
        };
        assert!(!after(&[0, 1, 2, 3]));
        assert!(after(&[0, 1, 2, 3, 59]));
        assert!(!after(&[0, 1, 2, 3, 60]));
        assert!(!after(&[0, 15, 30, 45, 60, 75, 90]));
    }

    #[test]
    fn the_wire_spelling_matches_the_names_serde_uses() {
        use ModuleState::{Crashloop, Degraded, Disabled, Draining, Ready, Starting, Stopped};
        for state in [
            Starting, Ready, Degraded, Draining, Stopped, Crashloop, Disabled,
        ] {
            assert_eq!(serde_json::json!(state), state.as_str());
        }
    }
}
