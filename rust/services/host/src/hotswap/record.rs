//! Recording a hot swap: the production caller `Outcome::record()` and
//! `RuntimeDb::record_swap` never had (task card C4b; `04 §2`, `04 §7`).
//!
//! # The gap this closes
//!
//! `hotswap::engine::Engine::swap` returns an [`Outcome`], `Outcome::record()` turns
//! it into a [`SwapOutcome`], and `RuntimeDb::record_swap` inserts the row — three
//! pieces that fit together and, before this module, had **no production caller**.
//! `cargo xtask`-visible evidence: `grep -rn '\.record_swap(' rust/services` matched
//! only `runtime_db.rs`'s own tests, and `Outcome::record()` was called only from
//! `services/host/tests/hot_swap.rs`. So `Engine::swap` returned a value that nobody
//! persisted and `hot_swaps` stayed empty forever, which makes the update panel
//! (`GET /api/update/status`, E15) permanently report "no history"
//! (`docs/rust-refactor/lanes/_gates/P1.md` §3.1 defect 7).
//!
//! # Why it is a free function and not a method on `Engine`
//!
//! `06 §3` red line 6 keeps `Engine` free of `rusqlite`: the engine is the eight-step
//! state machine and knows nothing about a database. Taking `&RuntimeDb` as a
//! parameter keeps that boundary while still giving the swap exactly one place to
//! land its row, and it means a test can point the same function at an in-memory
//! database without the engine growing a second construction path.
//!
//! # What is recorded, and when
//!
//! One row per attempt, **including the refusals**: `04 §2` row 1 requires the update
//! status to show *why* a package was refused, and that text is exactly
//! [`Outcome::reason`]. The row is written after the swap returns, never before, so a
//! host that dies mid-swap leaves no `activated` row for a generation that never served.

use std::sync::Mutex;

use crate::hotswap::engine::{CurrentGeneration, Engine, Outcome, Switcher};
use crate::hotswap::staging::{Policy, Stage};
use crate::runtime_db::{RuntimeDb, RuntimeDbError};

/// What one activation attempt was about, captured before the swap runs.
///
/// Captured rather than derived from the outcome because a refusal is exactly the
/// case where the outcome no longer has a usable manifest: `04 §2` row 1 deletes the
/// staging directory, so reading the version afterwards would race the deletion.
/// `04 §2` step 8 also keeps the *previous* stage, so "which version was this" cannot
/// be re-derived from the filesystem later either.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwapTarget {
    /// Module id.
    pub module: String,
    /// The generation being replaced, `None` on a first activation.
    pub from_generation: Option<u64>,
    /// The generation this attempt would install (`04 §2` step 3: `gen+1`).
    pub to_generation: u64,
    /// ADR-009: the app-package version, which is also the module's `version`.
    pub version: String,
    /// `data/modules/<id>/<sha>`'s `<sha>` (`02 §5`).
    pub package_sha256: String,
}

impl SwapTarget {
    /// Captures the target from a stage and the generation it replaces.
    ///
    /// `version` is read from the stage's `module.json` as **text**, not through
    /// `ModuleManifest`, because the call happens before step 2 validated it: a
    /// manifest that is about to be refused for a bad signature still has a version,
    /// and that version is what the operator has to see in the update panel. An
    /// unreadable document records `unknown`, which is honest — the row exists so the
    /// refusal is visible, not so the version is.
    #[must_use]
    pub fn from_stage(stage: &Stage, current: Option<&CurrentGeneration>) -> Self {
        Self {
            module: stage.module.clone(),
            from_generation: current.map(|generation| generation.generation),
            to_generation: current.map_or(1, |generation| generation.generation.saturating_add(1)),
            version: version_of(stage),
            package_sha256: stage.package_sha256.clone(),
        }
    }

    /// Appends this attempt to `hot_swaps`.
    ///
    /// This is the whole of the missing wiring: `Outcome::record()` picks the
    /// `outcome` column's spelling and `Outcome::reason()` the Chinese `reason`.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError`] when the insert is rejected. A caller must **log** that
    /// rather than fail the swap: the swap already happened and telling the operator
    /// "the upgrade failed" because a bookkeeping row could not be written would be
    /// worse than a gap in the history.
    pub fn record(&self, runtime: &RuntimeDb, outcome: &Outcome) -> Result<i64, RuntimeDbError> {
        runtime.record_swap(
            &self.module,
            self.from_generation,
            self.to_generation,
            &self.version,
            &self.package_sha256,
            outcome.record(),
            outcome.reason(),
        )
    }
}

/// `module.json`'s `version`, read as text so it works on a document step 2 has not
/// validated yet.
fn version_of(stage: &Stage) -> String {
    let text = std::fs::read_to_string(stage.manifest_path()).unwrap_or_default();
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|value| {
            value
                .get("version")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| "unknown".to_string())
}

/// **`04 §2` steps 2–8, plus the `hot_swaps` row that records how they went.**
///
/// The production entry point for an upgrade: `Engine::swap` plus
/// [`SwapTarget::record`]. Every outcome is recorded, so the update panel can show
/// both the activations and the (more interesting) refusals.
///
/// The write happens *after* the swap returns and is best effort: a failed insert
/// prints one line and the swap result is returned unchanged, because `04 §2`'s
/// contract is about which generation is serving, not about the bookkeeping.
pub async fn swap_and_record(
    engine: &Engine,
    runtime: &Mutex<RuntimeDb>,
    stage: &Stage,
    current: Option<CurrentGeneration>,
    policy: &Policy,
    switcher: &dyn Switcher,
) -> Outcome {
    let target = SwapTarget::from_stage(stage, current.as_ref());
    let outcome = engine.swap(stage, current, policy, switcher).await;
    record_or_report(runtime, &target, &outcome);
    outcome
}

/// [`swap_and_record`] with `04 §2` row 3's watch window (`Engine::swap_and_watch`).
///
/// Same recording rule. A `RolledBack` outcome is the one an operator most needs in
/// the history, and it only exists on this path.
///
/// The argument count is `Engine::swap_and_watch`'s plus the two this module adds
/// (`runtime` and the target); every one of them is a distinct piece of the caller's
/// state, so grouping them into a struct would only move the list.
#[allow(clippy::too_many_arguments)]
pub async fn swap_watch_and_record(
    engine: &Engine,
    runtime: &Mutex<RuntimeDb>,
    stage: &Stage,
    current: Option<CurrentGeneration>,
    policy: &Policy,
    switcher: &dyn Switcher,
    crash: &dyn Fn(u64) -> Option<String>,
    watch: std::time::Duration,
) -> Outcome {
    let target = SwapTarget::from_stage(stage, current.as_ref());
    let outcome = engine
        .swap_and_watch(stage, current, policy, switcher, crash, watch)
        .await;
    record_or_report(runtime, &target, &outcome);
    outcome
}

/// Writes the row, reporting a failure without replacing the outcome.
fn record_or_report(runtime: &Mutex<RuntimeDb>, target: &SwapTarget, outcome: &Outcome) {
    // A poisoned lock means another task panicked while holding `runtime.db`; the row
    // is still worth attempting, so take the inner value rather than skipping it.
    let runtime = runtime
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match target.record(&runtime, outcome) {
        Ok(id) => eprintln!(
            "host: 热替换记录已写入 runtime.db（hot_swaps#{id}，{} {}→{} outcome={}）",
            target.module,
            target
                .from_generation
                .map_or_else(|| "-".to_string(), |value| value.to_string()),
            target.to_generation,
            outcome.record().as_str()
        ),
        Err(error) => eprintln!(
            "host: 无法把热替换结果写入 runtime.db：{error}（替换本身已完成，历史缺一行）"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hotswap::staging::Stage;
    use crate::runtime_db::SwapOutcome;

    /// A manifest that passes `validate()`, built the way `supervisor.rs`'s own test
    /// builds one so this file does not grow a second hand-rolled document.
    fn manifest() -> contracts::manifest::ModuleManifest {
        use contracts::manifest::{
            Drain, DrainMode, Health, HotSwap, ModuleKind, ModuleRoute, Permissions, Platform,
            Protocol, Resources, StorageSpec,
        };
        contracts::ModuleManifest {
            schema: contracts::manifest::MANIFEST_SCHEMA,
            id: "catalog".to_string(),
            kind: ModuleKind::NativeModule,
            version: "1.2.02".to_string(),
            platform: vec![Platform::new("linux-amd64")],
            entry: "bin/mod-catalog".to_string(),
            protocol: Protocol::default(),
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

    fn stage(dir: &std::path::Path, version: &str) -> Stage {
        let sha = "a".repeat(64);
        let stage = Stage::new(dir, "catalog", &sha).expect("stage path");
        std::fs::create_dir_all(&stage.directory).expect("stage dir");
        std::fs::write(
            stage.manifest_path(),
            format!(r#"{{"schema":1,"id":"catalog","version":"{version}"}}"#),
        )
        .expect("manifest");
        stage
    }

    fn outcome(outcome: SwapOutcome) -> Outcome {
        use crate::hotswap::staging::ValidationFailure;
        match outcome {
            SwapOutcome::Refused => Outcome::Refused {
                reason: "签名校验失败：清单内容与公钥不匹配".to_string(),
                stage_deleted: true,
                failure: ValidationFailure::Stage("signature".to_string()),
                previous: None,
            },
            SwapOutcome::LaunchFailed => Outcome::LaunchFailed {
                reason: "新代次在就绪前退出（退出码 1）".to_string(),
                new_process_ended: true,
                failure: crate::hotswap::engine::LaunchFailure::Exited { code: Some(1) },
                previous: None,
            },
            SwapOutcome::RolledBack => Outcome::RolledBack {
                reason: "新代次第 2 代在 60 秒内进入 crashloop".to_string(),
                bad_version: "1.2.01".to_string(),
                restored_generation: 1,
                previous: None,
            },
            SwapOutcome::Activated => {
                // `Activated` needs a live `CurrentGeneration`, which a unit test has no
                // honest way to fabricate. The three refusal rows are the ones with a
                // Chinese reason, and they are what the update panel shows.
                panic!("covered by the integration test in tests/hot_swap.rs")
            }
        }
    }

    /// The row the update panel reads is written for every refusal, with the Chinese
    /// reason `04 §2` requires. This is the caller `grep -rn '\.record_swap('` was
    /// missing (`Panes/_gates/P1.md` §3.1 defect 7).
    #[test]
    fn every_refusal_lands_in_hot_swaps_with_its_reason() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runtime = RuntimeDb::open(dir.path()).expect("runtime.db");
        let stage = stage(dir.path(), "1.2.01");
        let target = SwapTarget::from_stage(&stage, None);
        assert_eq!(target.module, "catalog");
        assert_eq!(
            target.from_generation, None,
            "a first activation has no from"
        );
        assert_eq!(target.to_generation, 1);
        assert_eq!(target.version, "1.2.01");

        for spelling in [
            SwapOutcome::Refused,
            SwapOutcome::LaunchFailed,
            SwapOutcome::RolledBack,
        ] {
            let result = outcome(spelling);
            let id = target.record(&runtime, &result).expect("row written");
            assert!(id > 0);
            assert_eq!(result.record(), spelling);
        }

        let rows = runtime.swaps().expect("hot_swaps");
        assert_eq!(rows.len(), 3, "one row per attempt, including refusals");
        // Newest first: `swaps()` orders by id DESC.
        assert_eq!(rows[0].outcome, SwapOutcome::RolledBack);
        assert_eq!(rows[2].outcome, SwapOutcome::Refused);
        for row in &rows {
            assert_eq!(row.module, "catalog");
            assert_eq!(row.version, "1.2.01");
            assert_eq!(row.package_sha256, "a".repeat(64));
            let reason = row.reason.as_deref().unwrap_or_default();
            assert!(!reason.is_empty(), "a refusal must carry its reason");
            assert!(
                reason.chars().any(|character| character as u32 > 0x2e80),
                "the reason must be the Chinese text 04 §2 asks the update status to show: {reason}"
            );
        }
    }

    /// A second activation of the same module records `from_generation`, which is what
    /// makes `hot_swaps` a history rather than a list of attempts.
    #[test]
    fn the_generation_the_attempt_replaces_is_recorded() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runtime = RuntimeDb::open(dir.path()).expect("runtime.db");
        let stage = stage(dir.path(), "1.2.02");
        // A stand-in for the serving generation: only the number is read.
        let current = crate::hotswap::engine::CurrentGeneration {
            child: Box::new(FakeChild),
            generation: 7,
            socket: dir.path().join("7.sock"),
            manifest: manifest(),
            stage: None,
        };
        let target = SwapTarget::from_stage(&stage, Some(&current));
        assert_eq!(target.from_generation, Some(7));
        assert_eq!(target.to_generation, 8, "04 §2 step 3 installs gen+1");

        target
            .record(&runtime, &outcome(SwapOutcome::Refused))
            .expect("row");
        let row = runtime.last_swap("catalog").expect("query").expect("row");
        assert_eq!(row.from_generation, Some(7));
        assert_eq!(row.to_generation, 8);
    }

    /// An unreadable `module.json` still records the attempt: the row exists so the
    /// refusal is visible, not so the version is.
    #[test]
    fn an_unreadable_manifest_records_unknown_rather_than_panicking() {
        let dir = tempfile::tempdir().expect("tempdir");
        let stage = Stage::new(dir.path(), "catalog", &"b".repeat(64)).expect("stage");
        let target = SwapTarget::from_stage(&stage, None);
        assert_eq!(target.version, "unknown");
    }

    struct FakeChild;

    impl std::fmt::Debug for FakeChild {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("FakeChild")
        }
    }

    impl crate::hotswap::process::ChildProcess for FakeChild {
        fn pid(&self) -> Option<u32> {
            None
        }
        fn try_exit(&mut self) -> Option<Option<i32>> {
            Some(None)
        }
        fn wait(&mut self) -> crate::hotswap::process::WaitFuture<'_> {
            Box::pin(async { None })
        }
        fn terminate(&mut self) -> crate::hotswap::process::TerminateFuture<'_> {
            Box::pin(async {})
        }
    }
}
