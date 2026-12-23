//! Whether a version works: decides it for one that is new, and reports it for the others.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::launcher::releases::{Progress, Releases};
use crate::launcher::START_LIMIT;
use crate::lifecycle::{ModuleState, FAILURE_LIMIT};
use crate::logs::{note, LogFile, LogLevel};
use crate::supervisor::{ModuleStatus, Supervisor, RESTORING};

const LOOK: Duration = Duration::from_secs(1);
/// How long everything has to be ready without interruption.
const STEADY: Duration = Duration::from_secs(60);
/// Ends before the launcher's patience does, which cannot tell what is missing.
const LIMIT: Duration = START_LIMIT.saturating_sub(Duration::from_secs(10));
const REPORT_AFTER: Duration = Duration::from_secs(60);

/// What has to work: the core services and every module of the application, except those
/// the user switched off. Scraper plugins are not part of it, since they fail with the
/// sites they read.
#[derive(Debug, Clone, Default)]
pub(crate) struct Parts {
    /// Ids of what is started.
    pub(crate) started: Vec<String>,
    /// Id and reason of what cannot even be started.
    pub(crate) unusable: Vec<(String, String)>,
}

impl Parts {
    /// Id and reason of everything that is not ready.
    fn missing(&self, statuses: &[ModuleStatus], switched_off: &BTreeSet<String>) -> Vec<Missing> {
        let unusable = self.unusable.iter().map(|(id, reason)| Missing {
            id: id.clone(),
            trouble: Trouble::Unusable,
            reason: reason.clone(),
        });
        let started = self.started.iter().filter_map(|id| {
            let status = statuses.iter().find(|status| status.id == *id);
            let state = status.map(|status| status.state);
            let error = status.and_then(|status| status.last_error.as_deref());
            let trouble = match state {
                Some(ModuleState::Ready) => return None,
                Some(ModuleState::Disabled) => Trouble::Failing,
                _ if status.is_some_and(|status| status.keeps_failing) => Trouble::Failing,
                _ => Trouble::Waiting,
            };
            Some(Missing {
                id: id.clone(),
                trouble,
                reason: error.unwrap_or("还在启动").to_string(),
            })
        });
        let missing = unusable.chain(started);
        missing
            .filter(|part| !switched_off.contains(&part.id))
            .collect()
    }
}

/// What does not work at the moment.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct Readiness {
    /// Nothing can be ready while an unfinished restore is undone.
    pub(crate) restoring: bool,
    pub(crate) missing: Vec<Missing>,
}

pub(crate) async fn readiness(supervisor: &Supervisor, parts: &Parts) -> Readiness {
    let statuses = supervisor.statuses().await;
    Readiness {
        restoring: restoring(&statuses),
        missing: parts.missing(&statuses, &supervisor.switched_off().await),
    }
}

fn restoring(statuses: &[ModuleStatus]) -> bool {
    let reason = |status: &ModuleStatus| status.last_error.as_deref() == Some(RESTORING);
    statuses.iter().any(reason)
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Missing {
    pub(crate) id: String,
    pub(crate) trouble: Trouble,
    reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Trouble {
    Unusable,
    Failing,
    /// Only this can still end well.
    Waiting,
}

/// For the user.
pub(crate) fn list(missing: &[Missing]) -> String {
    let describe = |part: &Missing| {
        let trouble = match part.trouble {
            Trouble::Unusable => "无法启动",
            Trouble::Failing => "反复启动失败",
            Trouble::Waiting => "没有就绪",
        };
        format!("{} {trouble}：{}", part.id, part.reason)
    };
    missing.iter().map(describe).collect::<Vec<_>>().join("；")
}

/// Watches a new version. Completes only if it turns out not to work, with the reason.
pub(crate) async fn run(
    mut releases: Releases,
    package: String,
    supervisor: Supervisor,
    parts: Parts,
) -> String {
    let mut trial = Trial::new(Instant::now());
    loop {
        let statuses = supervisor.statuses().await;
        let missing = parts.missing(&statuses, &supervisor.switched_off().await);
        match trial.look(&statuses, missing, Instant::now()) {
            Verdict::Wait => {}
            // The launcher takes any change of the record as a sign of progress.
            Verdict::Busy => releases.touch(),
            Verdict::Works if releases.record(&package, Progress::Works) => {
                return std::future::pending().await;
            }
            // The disk is full; asked again after another while.
            Verdict::Works => trial = Trial::new(Instant::now()),
            Verdict::Useless(reason) => {
                // Here because the launcher sees nothing but an exit status.
                releases.give_up(&package, &reason);
                return reason;
            }
        }
        tokio::time::sleep(LOOK).await;
    }
}

/// Says once what did not start. There is no going back from this version.
pub(crate) async fn report(log: &std::sync::Mutex<LogFile>, supervisor: &Supervisor, parts: Parts) {
    tokio::time::sleep(REPORT_AFTER).await;
    let statuses = supervisor.statuses().await;
    let missing = parts.missing(&statuses, &supervisor.switched_off().await);
    if !missing.is_empty() {
        let text = format!("启动一分钟后仍没有就绪的模块：{}", list(&missing));
        note(log, LogLevel::Error, &text);
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Wait,
    Busy,
    Works,
    Useless(String),
}

#[derive(Debug)]
struct Trial {
    deadline: Instant,
    steady_since: Option<Instant>,
    /// The generation each part had first.
    first: BTreeMap<String, u64>,
}

impl Trial {
    fn new(now: Instant) -> Self {
        Self {
            deadline: now + LIMIT,
            steady_since: None,
            first: BTreeMap::new(),
        }
    }

    fn look(
        &mut self,
        statuses: &[ModuleStatus],
        mut missing: Vec<Missing>,
        now: Instant,
    ) -> Verdict {
        if restoring(statuses) {
            *self = Self::new(now);
            return Verdict::Busy;
        }
        for part in &mut missing {
            if self.keeps_failing(statuses, &part.id) {
                part.trouble = Trouble::Failing;
            }
        }
        if missing.is_empty() {
            let Some(since) = self.steady_since else {
                self.steady_since = Some(now);
                // The minute may end after the launcher's patience would.
                return Verdict::Busy;
            };
            return if now.saturating_duration_since(since) >= STEADY {
                Verdict::Works
            } else {
                Verdict::Wait
            };
        }
        self.steady_since = None;
        let timed_out = now >= self.deadline;
        if !timed_out {
            missing.retain(|part| part.trouble != Trouble::Waiting);
        }
        if missing.is_empty() {
            Verdict::Wait
        } else if timed_out {
            let minutes = START_LIMIT.as_secs() / 60;
            Verdict::Useless(format!(
                "{minutes} 分钟内没有全部启动成功：{}",
                list(&missing)
            ))
        } else {
            Verdict::Useless(list(&missing))
        }
    }

    /// The core services are tried again for ever, so their attempts have to be counted.
    fn keeps_failing(&mut self, statuses: &[ModuleStatus], id: &str) -> bool {
        let failed = |status: &&ModuleStatus| status.state == ModuleState::Crashloop;
        let status = statuses.iter().find(|status| status.id == id);
        let Some(status) = status.filter(failed) else {
            return false;
        };
        let first = *self
            .first
            .entry(id.to_string())
            .or_insert(status.generation);
        status.generation - first >= FAILURE_LIMIT as u64 - 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ModuleState::{Crashloop, Disabled, Ready, Starting};

    fn status(id: &str, state: ModuleState, generation: u64) -> ModuleStatus {
        ModuleStatus {
            id: id.to_string(),
            kind: "native-module".to_string(),
            version: "1.2.00".to_string(),
            state,
            generation,
            last_error: (state != Ready).then(|| format!("{state}")),
            needs_operator: false,
            keeps_failing: false,
            routes: Vec::new(),
        }
    }

    struct Watched {
        trial: Trial,
        parts: Parts,
        switched_off: BTreeSet<String>,
        start: Instant,
    }

    impl Watched {
        fn new() -> Self {
            let started = ["storaged", "catalog", "gateway"].map(str::to_string);
            let start = Instant::now();
            Self {
                trial: Trial::new(start),
                parts: Parts {
                    started: started.to_vec(),
                    unusable: Vec::new(),
                },
                switched_off: BTreeSet::new(),
                start,
            }
        }

        fn look(&mut self, statuses: &[ModuleStatus], second: u64) -> Verdict {
            let missing = self.parts.missing(statuses, &self.switched_off);
            let now = self.start + Duration::from_secs(second);
            self.trial.look(statuses, missing, now)
        }

        /// The states of `storaged`, `catalog` and `gateway`.
        fn states(&mut self, states: [ModuleState; 3], second: u64) -> Verdict {
            let ids = ["storaged", "catalog", "gateway"];
            let mut statuses: Vec<ModuleStatus> = ids
                .iter()
                .zip(states)
                .map(|(id, state)| status(id, state, 1))
                .collect();
            // A plugin's failures do not count.
            statuses.push(status("plugin-tmdb", Disabled, 9));
            self.look(&statuses, second)
        }
    }

    #[test]
    fn a_version_works_after_a_minute_with_everything_ready() {
        let mut watched = Watched::new();
        assert_eq!(watched.look(&[], 0), Verdict::Wait);
        assert_eq!(watched.states([Ready, Starting, Ready], 90), Verdict::Wait);
        assert_eq!(watched.states([Ready; 3], 100), Verdict::Busy);
        assert_eq!(watched.states([Ready; 3], 159), Verdict::Wait);
        assert_eq!(
            watched.states([Ready, Crashloop, Ready], 160),
            Verdict::Wait
        );
        assert_eq!(watched.states([Ready; 3], 161), Verdict::Busy);
        assert_eq!(watched.states([Ready; 3], 220), Verdict::Wait);
        assert_eq!(watched.states([Ready; 3], 221), Verdict::Works);
    }

    #[test]
    fn what_is_missing_at_the_end_is_named() {
        let mut watched = Watched::new();
        let end = LIMIT.as_secs();
        let late = [Ready, Starting, Ready];
        assert_eq!(watched.states(late, end - 1), Verdict::Wait);
        let reason = "5 分钟内没有全部启动成功：catalog 没有就绪：starting".to_string();
        assert_eq!(watched.states(late, end), Verdict::Useless(reason));

        // Slow, but in time: its minute may go on beyond the end.
        let mut watched = Watched::new();
        assert_eq!(watched.states(late, end - 2), Verdict::Wait);
        assert_eq!(watched.states([Ready; 3], end - 1), Verdict::Busy);
        assert_eq!(watched.states([Ready; 3], end + 58), Verdict::Wait);
        assert_eq!(watched.states([Ready; 3], end + 59), Verdict::Works);
    }

    #[test]
    fn there_is_no_waiting_for_what_cannot_start() {
        let mut watched = Watched::new();
        let given_up = [Ready, Disabled, Starting];
        let reason = "catalog 反复启动失败：disabled".to_string();
        assert_eq!(watched.states(given_up, 40), Verdict::Useless(reason));
        watched.switched_off = BTreeSet::from(["catalog".to_string()]);
        assert_eq!(watched.states([Ready, Disabled, Ready], 41), Verdict::Busy);

        watched.parts.unusable = vec![("scan".to_string(), "入口文件不存在".to_string())];
        let reason = "scan 无法启动：入口文件不存在".to_string();
        assert_eq!(watched.states([Ready; 3], 42), Verdict::Useless(reason));
        watched.switched_off.insert("scan".to_string());
        assert_eq!(watched.states([Ready; 3], 43), Verdict::Busy);
    }

    #[test]
    fn a_core_service_that_keeps_failing_ends_the_trial() {
        let mut watched = Watched::new();
        for generation in 1..FAILURE_LIMIT as u64 {
            let statuses = [status("gateway", Crashloop, generation)];
            assert_eq!(watched.look(&statuses, generation), Verdict::Wait);
        }
        let statuses = [status("gateway", Crashloop, FAILURE_LIMIT as u64)];
        let reason = "gateway 反复启动失败：crashloop".to_string();
        assert_eq!(watched.look(&statuses, 20), Verdict::Useless(reason));
    }

    #[test]
    fn a_restore_may_take_as_long_as_it_needs() {
        let mut watched = Watched::new();
        for generation in 1..20 {
            let mut storaged = status("storaged", Crashloop, generation);
            storaged.last_error = Some(RESTORING.to_string());
            let verdict = watched.look(&[storaged], generation * 100);
            assert_eq!(verdict, Verdict::Busy);
        }
        let starting = [Ready, Starting, Starting];
        assert_eq!(watched.states(starting, 1950), Verdict::Wait);
    }
}
