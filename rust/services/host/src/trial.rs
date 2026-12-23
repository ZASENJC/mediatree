//! The first run of a new version: tells the launcher whether it works.

use std::time::Duration;

use tokio::time::Instant;

use crate::launcher::releases::{Progress, Releases};
use crate::lifecycle::{ModuleState, FAILURE_LIMIT};
use crate::supervisor::{ModuleStatus, Supervisor, RESTORING};

/// Without these nothing works. Another module's trouble is shown to the user instead.
const NEEDED: [&str; 2] = ["storaged", "gateway"];
const LOOK: Duration = Duration::from_secs(1);
/// How long they have to be ready without interruption.
const STEADY: Duration = Duration::from_secs(60);

/// Completes only if `package` turns out not to work, with the reason.
pub(crate) async fn run(mut releases: Releases, package: String, supervisor: Supervisor) -> String {
    let mut trial = Trial::default();
    loop {
        match trial.look(&supervisor.statuses().await, Instant::now()) {
            Verdict::Wait => {}
            // The launcher takes any change of the record as a sign of progress.
            Verdict::Busy => {
                releases.record(&package, releases.progress(&package));
            }
            Verdict::Works if releases.record(&package, Progress::Works) => {
                return std::future::pending().await;
            }
            // The disk is full; asked again after another while.
            Verdict::Works => trial = Trial::default(),
            Verdict::Useless(reason) => {
                // Here because the launcher sees nothing but an exit status.
                releases.give_up(&package, &reason);
                return reason;
            }
        }
        tokio::time::sleep(LOOK).await;
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Wait,
    Busy,
    Works,
    Useless(String),
}

#[derive(Debug, Default)]
struct Trial {
    steady_since: Option<Instant>,
    /// The generation each needed service had first.
    first: [Option<u64>; NEEDED.len()],
}

impl Trial {
    fn look(&mut self, statuses: &[ModuleStatus], now: Instant) -> Verdict {
        let needed = NEEDED.map(|id| statuses.iter().find(|status| status.id == id));
        for (first, status) in self.first.iter_mut().zip(needed) {
            let Some(status) = status.filter(|status| status.generation > 0) else {
                continue;
            };
            if status.last_error.as_deref() == Some(RESTORING) {
                self.steady_since = None;
                return Verdict::Busy;
            }
            let first = *first.get_or_insert(status.generation);
            let failures = status.generation - first;
            if failures >= FAILURE_LIMIT as u64 && status.state != ModuleState::Ready {
                let reason = status.last_error.as_deref().unwrap_or("没有就绪");
                return Verdict::Useless(format!("{} 反复启动失败：{reason}", status.id));
            }
        }
        let ready = needed
            .iter()
            .all(|status| status.is_some_and(|status| status.state == ModuleState::Ready));
        if !ready {
            self.steady_since = None;
            return Verdict::Wait;
        }
        let since = *self.steady_since.get_or_insert(now);
        if now.saturating_duration_since(since) >= STEADY {
            Verdict::Works
        } else {
            Verdict::Wait
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(id: &str, state: ModuleState, generation: u64) -> ModuleStatus {
        ModuleStatus {
            id: id.to_string(),
            kind: "core-service".to_string(),
            version: "1.2.00".to_string(),
            state,
            generation,
            last_error: None,
            needs_operator: false,
            routes: Vec::new(),
        }
    }

    fn both(storaged: ModuleState, gateway: ModuleState) -> [ModuleStatus; 2] {
        [
            status("storaged", storaged, 1),
            status("gateway", gateway, 1),
        ]
    }

    #[test]
    fn a_version_works_after_a_minute_without_interruption() {
        use ModuleState::{Crashloop, Ready, Starting};
        let mut trial = Trial::default();
        let start = Instant::now();
        let mut look = |statuses: &[ModuleStatus], second| {
            trial.look(statuses, start + Duration::from_secs(second))
        };
        assert_eq!(look(&[], 0), Verdict::Wait);
        assert_eq!(look(&both(Ready, Starting), 90), Verdict::Wait);
        // Another module's failures do not count.
        let mut statuses = both(Ready, Ready).to_vec();
        statuses.push(status("catalog", Crashloop, 9));
        assert_eq!(look(&statuses, 100), Verdict::Wait);
        assert_eq!(look(&statuses, 159), Verdict::Wait);
        assert_eq!(look(&both(Ready, Crashloop), 160), Verdict::Wait);
        assert_eq!(look(&statuses, 161), Verdict::Wait);
        assert_eq!(look(&statuses, 220), Verdict::Wait);
        assert_eq!(look(&statuses, 221), Verdict::Works);
    }

    #[test]
    fn a_needed_service_that_keeps_failing_ends_the_trial() {
        let mut trial = Trial::default();
        let mut statuses = both(ModuleState::Ready, ModuleState::Starting);
        let now = Instant::now();
        for generation in 1..=FAILURE_LIMIT as u64 {
            statuses[1].generation = generation;
            assert_eq!(trial.look(&statuses, now), Verdict::Wait);
        }
        statuses[1].generation += 1;
        statuses[1].last_error = Some("进程退出，状态码 1".to_string());
        let reason = "gateway 反复启动失败：进程退出，状态码 1".to_string();
        assert_eq!(trial.look(&statuses, now), Verdict::Useless(reason));
    }

    #[test]
    fn a_restore_may_take_as_long_as_it_needs() {
        let mut trial = Trial::default();
        let mut statuses = both(ModuleState::Starting, ModuleState::Starting);
        statuses[0].last_error = Some(RESTORING.to_string());
        for generation in 1..20 {
            statuses[0].generation = generation;
            assert_eq!(trial.look(&statuses, Instant::now()), Verdict::Busy);
        }
    }
}
