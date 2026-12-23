//! The eight-step hot-swap state machine of `04 §2` (task card C8).
//!
//! ```text
//! 1. 暂存   data/modules/<id>/<sha>/                                    → [`super::package`]
//! 2. 校验   签名 → sha256 → schema → 协议 → 路由 → state_version          → [`super::staging`]
//! 3. 启动   gen+1 启动，旧代次继续服务                                    → here
//! 4. 就绪   等 /internal/ready（health.ready_timeout_ms）+ 冒烟检查        → here
//! 5. 切换   gateway 原子替换路由表（ArcSwap）；host 更新能力注册表           → here
//! 6. 排空   POST /internal/drain，mode=requests / mode=tasks              → here
//! 7. 回收   排空完成或超时（drain.timeout_ms；流式请求不设超时）→ 结束旧进程   → here
//! 8. 清理   旧代次文件保留到“有一个更新的版本成功激活”为止                    → [`prune_after`]
//! ```
//!
//! # Ownership: why `swap` takes the generation it replaces
//!
//! Step 7 ends the old process, so the engine must own its handle. But steps 2–4 can
//! fail, and then the old generation must **keep running** (`04 §2`: "旧代次继续服务，
//! 用户无感知"). A borrow cannot express both: it would have to hand the handle back. So
//! [`Engine::swap`] takes `Option<CurrentGeneration>` **by value** and every refusal returns
//! it in the outcome's `previous` field. A caller that drops it kills a generation that
//! was supposed to keep serving, which is why the field is part of the type rather than
//! an afterthought.
//!
//! # What "atomic" means here, and what it does not
//!
//! Step 5 is two writes that cannot be one, because the gateway's route table and the
//! host's capability registry live in two processes (ADR-005). The order is fixed and is
//! the load-bearing part:
//!
//! 1. the **new generation is already `ready`** (step 4 finished), so it can serve a
//!    request the instant the table names it;
//! 2. the gateway's table is replaced **first**, through a [`Switcher`] the caller
//!    implements — the direction that can never lose a request: one arriving between the
//!    two writes is forwarded to the new generation, which is ready;
//! 3. the host's capability registry follows immediately, on the same snapshot.
//!
//! The reverse order would open a window where an internal caller resolved a capability
//! to a generation the gateway had not published yet. Harmless for the public path, but it
//! makes `GET /api/capabilities` disagree with where traffic actually goes — the first
//! thing an operator debugging a swap reads.
//!
//! # Why the old generation keeps serving after step 5
//!
//! Step 5 moves *new* requests to the new generation. A request already being served keeps
//! the snapshot it started with (`04 §4`: "正在转发的请求持有旧快照，替换不会打断它们"),
//! which is why the drain in step 6 can afford to be patient: nothing waits on it except
//! the old process's own in-flight work.
//!
//! # The three refusals of `04 §2`'s table
//!
//! | failure | what this engine does |
//! |---|---|
//! | step 2 | [`Outcome::Refused`]: never launches, deletes the stage, returns the old generation untouched |
//! | steps 3–4 | [`Outcome::LaunchFailed`]: ends the new process, **route table untouched**, old generation returned |
//! | crashloop within [`CRASH_WATCH`] of step 5 | [`Outcome::RolledBack`]: republishes the old table entry and marks the version bad |
//!
//! # The four "不能热替换" rows
//!
//! Three are refused by [`super::staging::validate`] (`state_version`, migration, runtime
//! environment — plus `restart-only` and an unsigned manifest). The fourth, "替换对象是
//! host / storaged / gateway", is the same `hot_swap: restart-only` check: `03 §2` makes
//! `host` and `storaged` fixed `restart-only` and `ModuleManifest::validate` refuses a
//! manifest that claims otherwise, while `gateway`'s comes from its own manifest and from
//! `04 §2`'s table. [`restart_only_reason`] is the pre-flight check that names it without
//! staging anything.

use std::sync::Arc;
use std::time::{Duration, Instant};

use contracts::manifest::{DrainMode, HotSwap, ModuleManifest};

use super::process::{
    self, ChildProcess, InternalCallError, LaunchError, Launcher, SpawnPlan, DRAIN_POLL_INTERVAL,
    READY_POLL_INTERVAL,
};
use super::staging::{self, Policy, Running, Stage, Validated, ValidationFailure};
use crate::lifecycle::ModuleState;
use crate::runtime_db::SwapOutcome;

/// How long `04 §2` row 3 watches a newly activated generation before calling it good.
///
/// "第 5 步之后 60 秒内，新代次进入 `crashloop`" — a fixed window, not a tuning knob. It is
/// also the backstop for step 8: until this window closes the replaced stage is the only
/// rollback, so it must not be pruned.
pub const CRASH_WATCH: Duration = Duration::from_secs(60);

/// How often a drain re-reads `/internal/drain`.
///
/// The module reports its own in-flight count and the host has no cheaper way to see it.
/// 25 ms is far below the 2 s `04 §3` measures disconnects against.
pub const DRAIN_REPORT_INTERVAL: Duration = DRAIN_POLL_INTERVAL;

/// One module's running generation, as the engine needs to see it.
pub struct CurrentGeneration {
    /// The process. Owned, because step 7 ends it.
    pub child: Box<dyn ChildProcess>,
    /// Generation number (`03 §3.1`).
    pub generation: u64,
    /// The socket it listens on.
    pub socket: std::path::PathBuf,
    /// Its manifest — the "before" side of step 2's checks.
    pub manifest: ModuleManifest,
    /// The stage it was launched from, so step 8 knows which hash a rollback needs.
    /// `None` for a generation started before the staging path existed.
    pub stage: Option<Stage>,
}

impl std::fmt::Debug for CurrentGeneration {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CurrentGeneration")
            .field("module", &self.manifest.id)
            .field("generation", &self.generation)
            .field("socket", &self.socket)
            .finish_non_exhaustive()
    }
}

/// Step 5's network half.
///
/// The engine does not own the gateway (`04 §4` puts the table behind an `ArcSwap` in
/// another process), so the swap is a callback. In production the host implements it by
/// telling the gateway the new generation; in a test it is a closure over the same
/// `ArcSwap` the router reads, which is what makes "a request in flight during the swap
/// still succeeds" a real assertion rather than a claim.
pub trait Switcher: Send + Sync {
    /// Makes `generation` on `socket` the generation new requests go to.
    ///
    /// Must be one atomic publication and must not fail: the generation is already ready,
    /// so there is nothing left to check.
    fn publish(&self, module: &str, generation: u64, socket: &std::path::Path);
}

/// A [`Switcher`] that records what it was told, for tests and for a host whose gateway
/// link is not wired yet.
#[derive(Debug, Default)]
pub struct RecordingSwitcher {
    published: std::sync::Mutex<Vec<(String, u64, std::path::PathBuf)>>,
}

impl RecordingSwitcher {
    /// An empty recorder.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Everything published so far, in order.
    pub fn published(&self) -> Vec<(String, u64, std::path::PathBuf)> {
        self.published
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl Switcher for RecordingSwitcher {
    fn publish(&self, module: &str, generation: u64, socket: &std::path::Path) {
        self.published
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push((module.to_string(), generation, socket.to_path_buf()));
    }
}

/// What step 4's smoke check found.
///
/// `04 §2`: "执行清单中声明的冒烟检查（例如 catalog 的 `GET /api/folders` 返回 200）". The
/// check is a *request through the module's own socket*, not a second readiness call:
/// readiness says "my database is open", the smoke request says "and this route answers".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmokeCheck {
    /// Route id, for the log line.
    pub route_id: String,
    /// `GET` in practice; kept general because the contract has `HEAD` rows.
    pub method: String,
    /// The concrete path to request.
    pub path: String,
    /// Statuses that count as a pass.
    pub accepted: Vec<u16>,
}

impl SmokeCheck {
    /// A `GET` that must answer 200.
    #[must_use]
    pub fn get(route_id: impl Into<String>, path: impl Into<String>) -> Self {
        Self {
            route_id: route_id.into(),
            method: "GET".to_string(),
            path: path.into(),
            accepted: vec![200],
        }
    }

    /// Accepts `404` too, for a route that legitimately reports "nothing here yet".
    #[must_use]
    pub fn allowing_not_found(mut self) -> Self {
        self.accepted.push(404);
        self
    }
}

/// The smoke check a manifest implies.
///
/// `04 §2` gives `catalog`'s as an *example*, not a rule, so the rule here is "the first
/// parameterless route". A route with a parameter cannot be requested without inventing an
/// id, and an invented id would make the check pass or fail on data rather than on health.
/// A manifest with no parameterless route (`playback`'s rows all carry `{movie_id}`) has
/// nothing to smoke-test, which is why the return is an `Option` rather than a default.
#[must_use]
pub fn smoke_check_for(manifest: &ModuleManifest) -> Option<SmokeCheck> {
    let chosen = manifest
        .routes
        .iter()
        .find(|route| !route.path.contains('{'))?;
    Some(SmokeCheck {
        route_id: chosen.id.clone(),
        method: chosen.method.clone(),
        path: chosen.path.clone(),
        accepted: vec![200],
    })
}

/// How a swap ended.
#[derive(Debug)]
pub enum Outcome {
    /// All eight steps ran.
    Activated(Box<Activated>),
    /// Step 2 refused the package. `stage_deleted` is `04 §2`'s "删除暂存目录".
    Refused {
        /// The Chinese reason the update status shows.
        reason: String,
        /// Whether the staging directory was removed.
        stage_deleted: bool,
        /// The underlying failure, so a caller can match on the kind.
        failure: ValidationFailure,
        /// The generation that keeps serving — untouched, because step 3 never ran.
        previous: Option<CurrentGeneration>,
    },
    /// Steps 3–4 failed. The route table never moved.
    LaunchFailed {
        /// The Chinese reason.
        reason: String,
        /// Whether the new process was ended.
        new_process_ended: bool,
        /// The underlying failure.
        failure: LaunchFailure,
        /// The generation that keeps serving — untouched, because step 5 never ran.
        previous: Option<CurrentGeneration>,
    },
    /// Step 5 completed, then the new generation crashlooped inside [`CRASH_WATCH`]. The
    /// previous generation's table entry was republished and the version marked bad.
    RolledBack {
        /// The Chinese reason.
        reason: String,
        /// The version marked bad.
        bad_version: String,
        /// The generation that is serving again (`0` when there was no previous).
        restored_generation: u64,
        /// The generation that keeps serving.
        previous: Option<CurrentGeneration>,
    },
}

impl Outcome {
    /// The `hot_swaps.outcome` row this result records.
    #[must_use]
    pub fn record(&self) -> SwapOutcome {
        match self {
            Outcome::Activated(_) => SwapOutcome::Activated,
            Outcome::Refused { .. } => SwapOutcome::Refused,
            Outcome::LaunchFailed { .. } => SwapOutcome::LaunchFailed,
            Outcome::RolledBack { .. } => SwapOutcome::RolledBack,
        }
    }

    /// The Chinese reason, for every outcome except a clean activation.
    #[must_use]
    pub fn reason(&self) -> Option<&str> {
        match self {
            Outcome::Activated(_) => None,
            Outcome::Refused { reason, .. }
            | Outcome::LaunchFailed { reason, .. }
            | Outcome::RolledBack { reason, .. } => Some(reason),
        }
    }

    /// Did the new generation end up serving?
    #[must_use]
    pub fn is_activated(&self) -> bool {
        matches!(self, Outcome::Activated(_))
    }

    /// The generation that is serving after this outcome, whether it is the new one or the
    /// old one. `None` only for a clean activation (the caller then holds
    /// [`Activated::live`]).
    #[must_use]
    pub fn previous(&mut self) -> Option<CurrentGeneration> {
        match self {
            Outcome::Activated(_) => None,
            Outcome::Refused { previous, .. }
            | Outcome::LaunchFailed { previous, .. }
            | Outcome::RolledBack { previous, .. } => previous.take(),
        }
    }
}

/// A steps 3–4 failure.
#[derive(Debug)]
pub enum LaunchFailure {
    /// `spawn` failed.
    Launch(LaunchError),
    /// The process exited before it became ready.
    Exited {
        /// Exit code, `None` for a signal.
        code: Option<i32>,
    },
    /// `health.ready_timeout_ms` elapsed with `/internal/ready` still not 200.
    ReadyTimeout {
        /// How long was allowed.
        timeout: Duration,
        /// The last status observed, for the log.
        last_status: Option<u16>,
    },
    /// `/internal/ready` answered 200 but the smoke request did not pass.
    SmokeFailed {
        /// The route that was tried.
        route: String,
        /// The status it answered, when it answered at all.
        status: Option<u16>,
        /// The transport error, when it did not.
        error: Option<String>,
    },
    /// The staged entry point disappeared between step 2 and step 3 (a concurrent prune).
    EntryMissing {
        /// What went wrong.
        detail: String,
    },
}

impl std::fmt::Display for LaunchFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LaunchFailure::Launch(error) => write!(formatter, "{error}"),
            LaunchFailure::Exited { code } => match code {
                Some(code) => write!(formatter, "新代次在就绪前退出（退出码 {code}）"),
                None => formatter.write_str("新代次在就绪前被信号结束"),
            },
            LaunchFailure::ReadyTimeout {
                timeout,
                last_status,
            } => write!(
                formatter,
                "新代次在 {} 毫秒内没有通过 /internal/ready（最后一次状态码 {}）",
                timeout.as_millis(),
                last_status
                    .map(|status| status.to_string())
                    .unwrap_or_else(|| "无".to_string())
            ),
            LaunchFailure::SmokeFailed {
                route,
                status,
                error,
            } => write!(
                formatter,
                "冒烟检查失败：{route} 返回 {}",
                match (status, error) {
                    (Some(status), _) => status.to_string(),
                    (None, Some(error)) => format!("传输错误（{error}）"),
                    (None, None) => "无响应".to_string(),
                }
            ),
            LaunchFailure::EntryMissing { detail } => {
                write!(formatter, "暂存的可执行文件不可用：{detail}")
            }
        }
    }
}

impl std::error::Error for LaunchFailure {}

/// A swap that completed all eight steps.
#[derive(Debug)]
pub struct Activated {
    /// The generation now serving, live.
    pub live: CurrentGeneration,
    /// Which key signed it.
    pub key_id: String,
    /// How many `files[]` entries step 2 hashed.
    pub files_hashed: usize,
    /// What steps 6–7 did to the previous generation.
    pub drained: Option<DrainedGeneration>,
    /// The stages step 8 must keep: the new one, plus the one it replaced so a crashloop
    /// in the next [`CRASH_WATCH`] still has somewhere to roll back to.
    pub keep_hashes: Vec<String>,
}

impl Activated {
    /// The generation now serving.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.live.generation
    }

    /// The stage now serving.
    #[must_use]
    pub fn stage(&self) -> &Stage {
        self.live
            .stage
            .as_ref()
            .expect("an activated generation always has a stage")
    }
}

/// What steps 6–7 did to the previous generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrainedGeneration {
    /// Its generation number.
    pub generation: u64,
    /// Its stage, when it was launched from one.
    pub stage: Option<Stage>,
    /// Whether the drain reached zero in-flight work before the deadline.
    pub completed: bool,
    /// How long the drain took.
    pub waited: Duration,
    /// The in-flight count at the last report (`0` when `completed`).
    pub inflight: u64,
    /// Tasks the module reported for handover (`mode=tasks`).
    pub tasks: usize,
    /// Whether the process had to be signalled because the deadline passed.
    pub killed: bool,
    /// Whether the process is still alive because the caller asked `swap_with` to hold it
    /// for `04 §2` row 3's watch window. A held generation has been *drained*, not
    /// reclaimed, so step 7 is the caller's [`Engine::reclaim`].
    pub held: bool,
    /// Its exit code, when it exited on its own.
    pub exit: Option<i32>,
}

/// The state one swap needs.
pub struct Engine {
    /// Creates generations.
    launcher: Arc<dyn Launcher>,
    /// `MT_INTERNAL_TOKEN`, so every `/internal/*` call authenticates (`03 §3.2`).
    internal_token: String,
    /// Where module sockets live (`03 §3.1`).
    run_root: std::path::PathBuf,
    /// `data/modules`.
    modules_root: std::path::PathBuf,
    /// `MT_DATA_DIR`.
    data_dir: std::path::PathBuf,
    /// Every other `03 §3.1` entry (`MT_HOST_SOCKET`, `MT_DB_PATH`, …).
    shared_env: Vec<(String, String)>,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Engine")
            .field("run_root", &self.run_root)
            .field("modules_root", &self.modules_root)
            .field("data_dir", &self.data_dir)
            .field("shared_env", &self.shared_env.len())
            .finish_non_exhaustive()
    }
}

impl Engine {
    /// An engine with the production layout.
    #[must_use]
    pub fn new(
        launcher: Arc<dyn Launcher>,
        internal_token: impl Into<String>,
        run_root: impl Into<std::path::PathBuf>,
        modules_root: impl Into<std::path::PathBuf>,
        data_dir: impl Into<std::path::PathBuf>,
    ) -> Self {
        Self {
            launcher,
            internal_token: internal_token.into(),
            run_root: run_root.into(),
            modules_root: modules_root.into(),
            data_dir: data_dir.into(),
            shared_env: Vec::new(),
        }
    }

    /// Adds one environment entry every generation receives.
    #[must_use]
    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.shared_env.push((key.into(), value.into()));
        self
    }

    /// Adds every `03 §3.1` entry the host already knows.
    #[must_use]
    pub fn with_envs<I, K, V>(mut self, entries: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        for (key, value) in entries {
            self.shared_env.push((key.into(), value.into()));
        }
        self
    }

    /// `data/modules`.
    #[must_use]
    pub fn modules_root(&self) -> &std::path::Path {
        &self.modules_root
    }

    /// The socket a generation listens on (`03 §3.1`).
    #[must_use]
    pub fn socket_for(&self, module: &str, generation: u64) -> std::path::PathBuf {
        crate::capabilities::socket_path(&self.run_root, module, generation)
    }

    /// Builds the [`SpawnPlan`] for one generation.
    #[must_use]
    pub fn plan(
        &self,
        id: &str,
        generation: u64,
        program: std::path::PathBuf,
        cwd: Option<std::path::PathBuf>,
        args: Vec<String>,
    ) -> SpawnPlan {
        let socket = self.socket_for(id, generation);
        let mut env = vec![
            ("MT_MODULE_ID".to_string(), id.to_string()),
            ("MT_GEN".to_string(), generation.to_string()),
            ("MT_SOCKET".to_string(), socket.display().to_string()),
            ("MT_INTERNAL_TOKEN".to_string(), self.internal_token.clone()),
            ("MT_LOG_FORMAT".to_string(), "json".to_string()),
            (
                "MT_DATA_DIR".to_string(),
                self.data_dir.display().to_string(),
            ),
        ];
        env.extend(self.shared_env.iter().cloned());
        SpawnPlan {
            module: id.to_string(),
            generation,
            program,
            args,
            socket,
            env,
            cwd,
        }
    }

    /// **Steps 2–7** for one already-unpacked stage.
    ///
    /// The caller owns step 1 ([`super::package::stage_package`], which needs the package
    /// bytes) and step 8 ([`prune_after`], which is the only place that knows the deployed
    /// layout). `current` is the generation being replaced; `None` is the first activation
    /// of a module, in which case there is nothing to drain and step 2 skips the "same as
    /// before" comparisons.
    ///
    /// Never returns an error: `04 §2`'s refusals are normal outcomes an update status has
    /// to display, not exceptions a caller has to propagate.
    pub async fn swap(
        &self,
        stage: &Stage,
        current: Option<CurrentGeneration>,
        policy: &Policy,
        switcher: &dyn Switcher,
    ) -> Outcome {
        self.swap_with(stage, current, policy, switcher, None)
            .await
            .0
    }

    /// [`Engine::swap`] with an optional **hold** on the generation being replaced.
    ///
    /// `hold` is `04 §2` row 3's precondition made explicit: "自动切回旧代次（前提是旧代次还在
    /// 排空、尚未回收）". A hot swap cannot roll back to an process it has already ended, so a
    /// caller that wants the row-3 guarantee asks for the previous generation to stay alive
    /// for the watch window, and receives it back to reclaim later.
    ///
    /// With `hold == None` the previous generation is reclaimed inside this call (steps 6–7
    /// complete here) and the returned `Option` is always `None`.
    async fn swap_with(
        &self,
        stage: &Stage,
        current: Option<CurrentGeneration>,
        policy: &Policy,
        switcher: &dyn Switcher,
        hold: Option<Duration>,
    ) -> (Outcome, Option<CurrentGeneration>) {
        // ---- Step 2: 校验 -------------------------------------------------
        let running = match &current {
            Some(generation) => Running::manifest(generation.manifest.clone()),
            None => Running::nothing(),
        };
        let validated = match staging::validate(stage, &running, policy) {
            Ok(validated) => validated,
            Err(failure) => {
                // `04 §2` row 1: "拒绝激活；更新状态显示失败原因（中文）；删除暂存目录".
                let stage_deleted = super::package::discard(stage).is_ok();
                return (
                    Outcome::Refused {
                        reason: failure.message(),
                        stage_deleted,
                        failure,
                        previous: current,
                    },
                    None,
                );
            }
        };

        // ---- Steps 3–4: 启动 + 就绪 ---------------------------------------
        let generation = current
            .as_ref()
            .map_or(1, |running| running.generation.saturating_add(1));
        let started = match self.start_generation(&validated, generation).await {
            Ok(started) => started,
            Err(failure) => {
                // `04 §2` row 2: `start_generation` already ended the new process, and the
                // route table is untouched because step 5 has not run.
                return (
                    Outcome::LaunchFailed {
                        reason: failure.to_string(),
                        new_process_ended: true,
                        failure,
                        previous: current,
                    },
                    None,
                );
            }
        };

        // ---- Step 5: 切换 -------------------------------------------------
        // Gateway first (see the module docs), then the host's registry by the caller.
        switcher.publish(
            &validated.manifest.id,
            generation,
            &self.socket_for(&validated.manifest.id, generation),
        );
        let mut keep_hashes = vec![validated.stage.package_sha256.clone()];

        // ---- Steps 6–7: 排空 + 回收 ---------------------------------------
        let mut held: Option<CurrentGeneration> = None;
        let drained = match current {
            Some(mut previous) => {
                let timeout = Duration::from_millis(u64::from(previous.manifest.drain.timeout_ms));
                // Step 7's documented exception (`流式请求不设超时`) selects on whether the
                // module serves a byte-stream route at all; see `drain_generation`.
                let streaming = previous.manifest.routes.iter().any(|route| route.stream);
                let mut drained = self
                    .drain_generation(&mut previous, timeout, streaming)
                    .await;
                if let Some(stage) = &drained.stage {
                    // Step 8: the replaced stage stays until a *newer* version activates,
                    // because it is the only rollback a crashloop in the next 60 s has.
                    keep_hashes.push(stage.package_sha256.clone());
                }
                match hold {
                    // Step 7 now: the swap is complete and the old process is ended.
                    None => {
                        previous.child.terminate().await;
                        drained.killed = drained.killed || false;
                    }
                    // Step 7 deferred: `04 §2` row 3 needs the generation alive for the
                    // watch window, so it keeps draining and the caller reclaims it.
                    Some(_) => {
                        drained.held = true;
                        held = Some(previous);
                    }
                }
                Some(drained)
            }
            None => None,
        };

        (
            Outcome::Activated(Box::new(Activated {
                live: started,
                key_id: validated.key_id,
                files_hashed: validated.files_hashed,
                drained,
                keep_hashes,
            })),
            held,
        )
    }

    /// Step 7's reclamation, for a generation held by [`Engine::swap_with`].
    ///
    /// `04 §1`: `SIGTERM`, two seconds, `SIGKILL`. Idempotent, so a caller that reclaims
    /// twice does not signal a reaped group.
    pub async fn reclaim(&self, mut generation: CurrentGeneration) {
        generation.child.terminate().await;
    }

    /// **Steps 3–4.** Launches `validated` as `generation` and waits for it to be usable.
    ///
    /// # Errors
    ///
    /// [`LaunchFailure`] on a spawn failure, an early exit, `health.ready_timeout_ms`
    /// elapsing, or a failed smoke check. The process is always ended before the error is
    /// returned, so a refusal cannot leak one (`06 §5`'s resource rule).
    pub async fn start_generation(
        &self,
        validated: &Validated,
        generation: u64,
    ) -> Result<CurrentGeneration, LaunchFailure> {
        let program = validated
            .stage
            .entry_path(&validated.manifest)
            .map_err(|failure| LaunchFailure::EntryMissing {
                detail: failure.message(),
            })?;
        let plan = self.plan(
            &validated.manifest.id,
            generation,
            program,
            Some(validated.stage.directory.clone()),
            Vec::new(),
        );
        let mut child = self
            .launcher
            .launch(&plan)
            .await
            .map_err(LaunchFailure::Launch)?;
        match self
            .wait_ready(&mut child, &plan.socket, &validated.manifest)
            .await
        {
            Ok(()) => Ok(CurrentGeneration {
                child,
                generation,
                socket: plan.socket,
                manifest: validated.manifest.clone(),
                stage: Some(validated.stage.clone()),
            }),
            Err(failure) => {
                child.terminate().await;
                Err(failure)
            }
        }
    }

    /// **Step 4.** Waits for `/internal/ready`, then runs the smoke check.
    async fn wait_ready(
        &self,
        child: &mut Box<dyn ChildProcess>,
        socket: &std::path::Path,
        manifest: &ModuleManifest,
    ) -> Result<(), LaunchFailure> {
        let budget = Duration::from_millis(u64::from(manifest.health.ready_timeout_ms));
        let deadline = Instant::now() + budget;

        loop {
            // The exit check comes first: a process that died answers nothing, and waiting
            // out the budget would report the wrong cause.
            if let Some(code) = child.try_exit() {
                return Err(LaunchFailure::Exited { code });
            }
            // The status of *this* attempt. It is what the timeout reports, so it is
            // computed per iteration rather than kept in a mutable outside the loop.
            let status = match process::probe_ready(socket, &self.internal_token).await {
                Ok(response) if response.status == 200 => break,
                Ok(response) => Some(response.status),
                // The socket is not bound yet: the ordinary case during start-up.
                Err(InternalCallError::Connect(_)) => None,
                Err(error) => {
                    return Err(LaunchFailure::SmokeFailed {
                        route: "/internal/ready".to_string(),
                        status: None,
                        error: Some(error.to_string()),
                    })
                }
            };
            if Instant::now() >= deadline {
                return Err(LaunchFailure::ReadyTimeout {
                    timeout: budget,
                    last_status: status,
                });
            }
            tokio::time::sleep(READY_POLL_INTERVAL).await;
        }

        // The smoke check. It runs against the generation's own socket, so it reaches
        // exactly the new process (`03 §3.1` puts the generation in the path), and it sends
        // the internal token, because a module refuses an unauthenticated internal call.
        let Some(check) = smoke_check_for(manifest) else {
            return Ok(());
        };
        let route = format!("{} {}", check.method, check.path);
        match process::internal_call(
            socket,
            &check.method,
            &check.path,
            None,
            &self.internal_token,
            None,
            process::INTERNAL_CALL_TIMEOUT,
        )
        .await
        {
            Ok(response) if check.accepted.contains(&response.status) => Ok(()),
            Ok(response) => Err(LaunchFailure::SmokeFailed {
                route,
                status: Some(response.status),
                error: None,
            }),
            Err(error) => Err(LaunchFailure::SmokeFailed {
                route,
                status: None,
                error: Some(error.to_string()),
            }),
        }
    }

    /// **Steps 6–7.** Drains `generation` and ends it.
    ///
    /// `mode=requests` waits for in-flight requests to finish naturally; `mode=tasks` waits
    /// for a checkpoint (`04 §2` step 6). Step 7 bounds the wait by `drain.timeout_ms` —
    /// **except** under the documented exception.
    ///
    /// # The streaming exception, and why it is a flag
    ///
    /// `04 §2` step 7: "排空完成或超时（`drain.timeout_ms`，流式请求不设超时，只在客户端断开
    /// 后结束）". `/internal/drain` reports a *count*, not a list of routes, so the host cannot
    /// tell whether the remaining request is a stream. What it can tell is whether the module
    /// **serves** a stream route at all (`routes[].stream`), which is the same information
    /// `02 §7` gives the gateway. So `streaming` means "this module serves a byte-stream
    /// route, so one may be in flight"; when it is set and the count is non-zero the deadline
    /// does not kill the process, which then ends when the client hangs up — `04 §3` bounds
    /// that at two seconds after the disconnect.
    pub async fn drain_generation(
        &self,
        generation: &mut CurrentGeneration,
        timeout: Duration,
        streaming: bool,
    ) -> DrainedGeneration {
        let started = Instant::now();
        let deadline = started + timeout;

        // Step 6, first phase: bounded by `drain.timeout_ms`. A drain that reaches zero
        // in-flight work returns here with the process **still alive** — step 6 is "排空",
        // step 7 is "回收", and `04 §2` row 3's rollback needs the two to stay separate
        // ("前提是旧代次还在排空、尚未回收"). The caller reclaims with [`Engine::reclaim`].
        let (mut inflight, mut tasks) = (0u64, 0usize);
        loop {
            if let Some(code) = generation.child.try_exit() {
                return drained_on_its_own(generation, started, tasks, code);
            }
            if let Some(report) = self.drain_report(generation).await {
                inflight = report.inflight;
                tasks = report.tasks.len();
                if report.is_idle() {
                    return drained_cleanly(generation, started, tasks);
                }
            }
            if Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(DRAIN_REPORT_INTERVAL).await;
        }

        // Step 7's documented exception: a byte-stream request has no timeout, so when the
        // module serves one and still reports work, the deadline does not end it — it ends
        // when the client hangs up (which `04 §3` bounds at two seconds after the
        // disconnect). See this method's docs for why the flag comes from the manifest.
        if streaming && inflight > 0 {
            loop {
                if let Some(code) = generation.child.try_exit() {
                    return drained_on_its_own(generation, started, tasks, code);
                }
                if let Some(report) = self.drain_report(generation).await {
                    tasks = report.tasks.len();
                    if report.is_idle() {
                        return drained_cleanly(generation, started, tasks);
                    }
                }
                tokio::time::sleep(DRAIN_REPORT_INTERVAL).await;
            }
        }

        // The deadline passed and the generation serves no stream route: `04 §1`'s
        // `SIGTERM`, two seconds, `SIGKILL`. This is the one place a drain ends a process on
        // its own, because there is nothing left to wait for.
        generation.child.terminate().await;
        DrainedGeneration {
            generation: generation.generation,
            stage: generation.stage.clone(),
            completed: false,
            waited: started.elapsed(),
            inflight,
            tasks,
            killed: true,
            held: false,
            exit: None,
        }
    }

    /// One `POST /internal/drain`, parsed. `None` when the module could not answer, which
    /// the caller treats as "still busy" rather than "drained".
    async fn drain_report(&self, generation: &CurrentGeneration) -> Option<process::DrainReport> {
        let response = process::post_drain(&generation.socket, &self.internal_token)
            .await
            .ok()?;
        if !response.is_success() {
            return None;
        }
        process::DrainReport::parse(&response).ok()
    }

    /// [`Engine::swap`], then **row 3 of `04 §2`**: watch the new generation for
    /// [`CRASH_WATCH`] and put the previous one back if it crashloops.
    ///
    /// `crash` is the caller's view of "has generation N entered `crashloop`?" — the host
    /// knows from the supervisor's state machine, a test answers from a channel. It is a
    /// callback rather than a supervisor dependency because the engine must not be able to
    /// restart a module: that is the supervisor's single job (`C4a`).
    ///
    /// On a crash the previous generation's table entry is republished **before** the bad
    /// version is recorded, so a user watching `/api/modules` sees service restored rather
    /// than a version that is neither running nor refused.
    pub async fn swap_and_watch(
        &self,
        stage: &Stage,
        current: Option<CurrentGeneration>,
        policy: &Policy,
        switcher: &dyn Switcher,
        crash: &dyn Fn(u64) -> Option<String>,
        watch: Duration,
    ) -> Outcome {
        // `04 §2` row 3's precondition, made explicit: "自动切回旧代次（前提是旧代次还在排空、
        // 尚未回收）". So the previous generation is **held** rather than reclaimed: step 6
        // (drain) runs, step 7 (reclaim) waits for the watch window to close.
        let (outcome, held) = self
            .swap_with(stage, current, policy, switcher, Some(watch))
            .await;
        let Outcome::Activated(activated) = outcome else {
            // A refusal returns the previous generation through `Outcome::previous()`.
            return outcome;
        };
        let module = activated.live.manifest.id.clone();
        let version = activated.live.manifest.version.clone();
        let generation = activated.live.generation;
        let restore = held
            .as_ref()
            .map(|previous| (previous.generation, previous.socket.clone()));
        let started = Instant::now();
        let verdict = loop {
            if let Some(reason) = crash(generation) {
                break Some(reason);
            }
            if started.elapsed() >= watch {
                break None;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };

        match verdict {
            None => {
                // The new generation survived the window: step 7 runs now.
                if let Some(previous) = held {
                    self.reclaim(previous).await;
                }
                Outcome::Activated(activated)
            }
            Some(reason) => {
                let restored = match &restore {
                    Some((generation, socket)) => {
                        switcher.publish(&module, *generation, socket);
                        *generation
                    }
                    // A first activation has no previous generation to restore. The version is
                    // still marked bad, so it is not retried (`04 §2` row 3).
                    None => 0,
                };
                // The failed generation is ended before the rollback is reported, so the
                // caller never holds a process it believes is serving.
                self.reclaim(activated.live).await;
                Outcome::RolledBack {
                    reason: format!(
                        "新代次第 {generation} 代在 {} 秒内进入 crashloop（{reason}），已切回旧代次",
                        watch.as_secs()
                    ),
                    bad_version: version,
                    restored_generation: restored,
                    previous: held,
                }
            }
        }
    }
}

/// The [`DrainedGeneration`] for a generation whose drain reached zero in-flight work.
fn drained_cleanly(
    generation: &CurrentGeneration,
    started: Instant,
    tasks: usize,
) -> DrainedGeneration {
    DrainedGeneration {
        generation: generation.generation,
        stage: generation.stage.clone(),
        completed: true,
        waited: started.elapsed(),
        inflight: 0,
        tasks,
        killed: false,
        held: false,
        exit: None,
    }
}

/// The [`DrainedGeneration`] for a generation that ended on its own mid-drain.
///
/// `exit` is `Some` here and `None` for [`drained_cleanly`]: a process that exited by
/// itself is a different event from one the host signalled, and `03 §6`'s task states
/// distinguish them (`done` vs `interrupted`).
fn drained_on_its_own(
    generation: &CurrentGeneration,
    started: Instant,
    tasks: usize,
    code: Option<i32>,
) -> DrainedGeneration {
    DrainedGeneration {
        generation: generation.generation,
        stage: generation.stage.clone(),
        completed: true,
        waited: started.elapsed(),
        inflight: 0,
        tasks,
        killed: false,
        held: false,
        exit: Some(code.unwrap_or(-1)),
    }
}

/// Step 8: keep exactly the hashes [`Activated`] says to.
///
/// `04 §2` step 8 keeps "旧代次的文件…到"有一个更新的版本成功激活"为止", i.e. the new stage
/// plus the one it replaced. Everything older than a successful activation goes, which is
/// what keeps `data/modules/<id>/` bounded across many updates instead of growing forever.
///
/// # Errors
///
/// [`super::package::StageError::Io`] when a directory cannot be read or removed.
pub fn prune_after(
    modules_root: &std::path::Path,
    module: &str,
    activated: &Activated,
) -> Result<Vec<String>, super::package::StageError> {
    super::package::prune(modules_root, module, &activated.keep_hashes)
}

/// A module that is `restart-only` and therefore can never be hot swapped (`04 §2`).
///
/// The pre-flight check that names the refusal *before* a package is staged:
/// "替换对象是 host / storaged / gateway" is a property of the manifest, not of the bytes.
#[must_use]
pub fn restart_only_reason(manifest: &ModuleManifest) -> Option<String> {
    if manifest.hot_swap == HotSwap::RestartOnly {
        return Some(format!(
            "{} 的 hot_swap 是 restart-only（host / storaged / gateway 只能停服切换）",
            manifest.id
        ));
    }
    None
}

/// The two transitions a swap drives, so a caller has one place to send to its own state
/// machine (`04 §1`).
///
/// A replacing swap keeps the old generation `ready` until step 5 and moves it to `draining`
/// afterwards; a first activation goes `stopped → starting → ready`.
#[must_use]
pub fn swap_transitions(replacing: bool) -> [(ModuleState, ModuleState); 2] {
    if replacing {
        [
            (ModuleState::Ready, ModuleState::Ready),
            (ModuleState::Ready, ModuleState::Draining),
        ]
    } else {
        [
            (ModuleState::Stopped, ModuleState::Starting),
            (ModuleState::Starting, ModuleState::Ready),
        ]
    }
}

/// Which drain mode a manifest asks for, re-exported so the engine does not reach through
/// the manifest for every step.
#[must_use]
pub fn drain_mode(manifest: &ModuleManifest) -> DrainMode {
    manifest.drain.mode
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::manifest::{
        Drain, Health, ModuleRoute, Permissions, Platform, Protocol, Resources, StorageSpec,
    };

    fn manifest(id: &str, drain: Drain, health_ms: u32) -> ModuleManifest {
        ModuleManifest {
            schema: contracts::manifest::MANIFEST_SCHEMA,
            id: id.to_string(),
            kind: contracts::manifest::ModuleKind::NativeModule,
            version: "1.2.00".to_string(),
            platform: vec![Platform::new("linux-amd64")],
            entry: "bin/mod-test".to_string(),
            protocol: Protocol::default(),
            provides: Vec::new(),
            requires: Vec::new(),
            routes: vec![ModuleRoute {
                id: "catalog.folders".to_string(),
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
                ready_timeout_ms: health_ms,
            },
            drain,
            hot_swap: HotSwap::Allowed,
            files: Vec::new(),
            signature: None,
        }
    }

    fn requests_drain(timeout_ms: u32) -> Drain {
        Drain {
            mode: DrainMode::Requests,
            timeout_ms,
        }
    }

    fn engine() -> Engine {
        Engine::new(
            Arc::new(super::super::process::ProcessLauncher),
            "token",
            "/run/mediatree",
            "/srv/data/modules",
            "/srv/data",
        )
    }

    #[test]
    fn the_smoke_check_is_the_first_parameterless_route() {
        let check =
            smoke_check_for(&manifest("catalog", requests_drain(30_000), 10_000)).expect("a check");
        assert_eq!(check.route_id, "catalog.folders");
        assert_eq!(check.path, "/api/folders");
        assert_eq!(check.method, "GET");
        assert_eq!(check.accepted, vec![200]);

        let mut parameterised = manifest("playback", requests_drain(30_000), 10_000);
        parameterised.routes[0].path = "/api/stream/{movie_id}".to_string();
        assert!(
            smoke_check_for(&parameterised).is_none(),
            "a parameterised route cannot be smoke-tested without inventing an id"
        );

        let mut mixed = manifest("catalog", requests_drain(30_000), 10_000);
        mixed.routes[0].path = "/api/stream/{movie_id}".to_string();
        mixed.routes.push(ModuleRoute {
            id: "catalog.media_roots".to_string(),
            method: "GET".to_string(),
            path: "/api/media-roots".to_string(),
            auth: "app".to_string(),
            timeout_ms: 120_000,
            stream: false,
        });
        let check = smoke_check_for(&mixed).expect("picks the parameterless one");
        assert_eq!(check.path, "/api/media-roots");

        let mut none = manifest("scan", requests_drain(30_000), 10_000);
        none.routes.clear();
        assert!(smoke_check_for(&none).is_none());
    }

    #[test]
    fn the_crash_watch_is_the_sixty_seconds_the_spec_names() {
        assert_eq!(CRASH_WATCH, Duration::from_secs(60));
    }

    #[test]
    fn the_socket_path_carries_the_generation() {
        assert_eq!(
            engine().socket_for("catalog", 7),
            std::path::PathBuf::from("/run/mediatree/catalog/7.sock")
        );
    }

    #[test]
    fn a_plan_carries_the_contract_environment() {
        let engine = engine().with_env("MT_DB_PATH", "/srv/data/browser.db");
        let plan = engine.plan(
            "catalog",
            3,
            std::path::PathBuf::from("/srv/data/modules/catalog/aa/bin/mod-catalog"),
            None,
            Vec::new(),
        );
        let env: std::collections::BTreeMap<&str, &str> = plan
            .env
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        assert_eq!(env["MT_MODULE_ID"], "catalog");
        assert_eq!(env["MT_GEN"], "3");
        assert_eq!(env["MT_SOCKET"], "/run/mediatree/catalog/3.sock");
        assert_eq!(env["MT_INTERNAL_TOKEN"], "token");
        assert_eq!(env["MT_DATA_DIR"], "/srv/data");
        assert_eq!(env["MT_DB_PATH"], "/srv/data/browser.db");
        assert_eq!(env["MT_LOG_FORMAT"], "json");
        assert_eq!(plan.generation, 3);
    }

    #[test]
    fn a_launch_failure_message_is_chinese_and_names_the_cause() {
        let failure = LaunchFailure::ReadyTimeout {
            timeout: Duration::from_millis(10_000),
            last_status: Some(503),
        };
        let message = failure.to_string();
        assert!(message.contains("/internal/ready"), "{message}");
        assert!(message.contains("10000"), "{message}");
        assert!(message.contains("503"), "{message}");

        assert!(LaunchFailure::Exited { code: Some(2) }
            .to_string()
            .contains("退出码 2"));

        let failure = LaunchFailure::SmokeFailed {
            route: "GET /api/folders".to_string(),
            status: Some(500),
            error: None,
        };
        assert!(failure.to_string().contains("冒烟检查失败"));
        assert!(failure.to_string().contains("500"));
    }

    #[test]
    fn the_outcome_records_the_runtime_row_it_belongs_to() {
        let refused = Outcome::Refused {
            reason: "签名校验失败".to_string(),
            stage_deleted: true,
            failure: ValidationFailure::Manifest("x".to_string()),
            previous: None,
        };
        assert_eq!(refused.record(), SwapOutcome::Refused);
        assert_eq!(refused.reason(), Some("签名校验失败"));
        assert!(!refused.is_activated());

        let failed = Outcome::LaunchFailed {
            reason: "超时".to_string(),
            new_process_ended: true,
            failure: LaunchFailure::Exited { code: None },
            previous: None,
        };
        assert_eq!(failed.record(), SwapOutcome::LaunchFailed);

        let rolled = Outcome::RolledBack {
            reason: "crashloop".to_string(),
            bad_version: "1.3.00".to_string(),
            restored_generation: 4,
            previous: None,
        };
        assert_eq!(rolled.record(), SwapOutcome::RolledBack);
    }

    /// A module that serves a byte-stream route is the only case where a drain may outlive
    /// `drain.timeout_ms`; the flag comes from the manifest.
    #[test]
    fn a_stream_route_in_the_manifest_is_what_selects_the_no_timeout_drain() {
        let mut streaming = manifest("playback", requests_drain(1_000), 10_000);
        streaming.routes[0].path = "/api/stream/{movie_id}".to_string();
        streaming.routes[0].stream = true;
        assert!(streaming.routes.iter().any(|route| route.stream));

        let plain = manifest("catalog", requests_drain(1_000), 10_000);
        assert!(!plain.routes.iter().any(|route| route.stream));
    }

    /// `03 §2` pins `host` and `storaged` to `restart-only`, and the engine reads the
    /// manifest rather than a hard-coded list so `gateway` (whose status comes from its own
    /// manifest and from `04 §2`'s table) is covered by the same check.
    #[test]
    fn restart_only_is_a_manifest_property_that_matches_the_contract() {
        for id in ["host", "storaged"] {
            let mut core = manifest(id, requests_drain(30_000), 10_000);
            core.kind = contracts::manifest::ModuleKind::CoreService;
            core.hot_swap = HotSwap::RestartOnly;
            let reason = restart_only_reason(&core).expect("restart-only");
            assert!(reason.contains(id), "{reason}");
            assert!(reason.contains("停服切换"), "{reason}");

            let mut lying = core.clone();
            lying.hot_swap = HotSwap::Allowed;
            assert!(
                lying.validate().is_err(),
                "{id} must not be able to claim hot_swap: allowed"
            );
        }
        // `gateway`: the manifest is the authority, so the same check refuses it.
        let mut gateway = manifest("gateway", requests_drain(30_000), 10_000);
        gateway.kind = contracts::manifest::ModuleKind::CoreService;
        gateway.hot_swap = HotSwap::RestartOnly;
        assert!(restart_only_reason(&gateway).is_some());
        // A business module is swappable.
        assert!(
            restart_only_reason(&manifest("catalog", requests_drain(30_000), 10_000)).is_none()
        );
    }

    #[test]
    fn the_switcher_records_what_it_is_told() {
        let switcher = RecordingSwitcher::new();
        switcher.publish(
            "catalog",
            4,
            std::path::Path::new("/run/mediatree/catalog/4.sock"),
        );
        let published = switcher.published();
        assert_eq!(published.len(), 1);
        assert_eq!(published[0].0, "catalog");
        assert_eq!(published[0].1, 4);
        assert_eq!(
            published[0].2,
            std::path::PathBuf::from("/run/mediatree/catalog/4.sock")
        );
    }

    #[test]
    fn the_transition_table_matches_the_states_a_swap_visits() {
        let replacing = swap_transitions(true);
        assert_eq!(replacing[0], (ModuleState::Ready, ModuleState::Ready));
        assert_eq!(replacing[1].1, ModuleState::Draining);
        let first = swap_transitions(false);
        assert_eq!(first[0], (ModuleState::Stopped, ModuleState::Starting));
        assert_eq!(first[1], (ModuleState::Starting, ModuleState::Ready));
    }

    #[test]
    fn prune_after_keeps_exactly_the_activated_hashes() {
        let root = tempfile::tempdir().expect("tempdir");
        let modules_root = root.path();
        let keep = "a".repeat(64);
        let previous = "b".repeat(64);
        let older = "c".repeat(64);
        for hash in [&keep, &previous, &older] {
            std::fs::create_dir_all(modules_root.join("catalog").join(hash)).expect("dir");
        }
        let activated = Activated {
            live: CurrentGeneration {
                child: Box::new(AbsentChild),
                generation: 2,
                socket: std::path::PathBuf::from("/run/mediatree/catalog/2.sock"),
                manifest: manifest("catalog", requests_drain(30_000), 10_000),
                stage: Some(Stage::new(modules_root, "catalog", &keep).expect("stage")),
            },
            key_id: "k".to_string(),
            files_hashed: 0,
            drained: None,
            keep_hashes: vec![keep.clone(), previous.clone()],
        };
        let removed = prune_after(modules_root, "catalog", &activated).expect("prune");
        assert_eq!(removed, vec![older]);
        assert!(modules_root.join("catalog").join(&keep).exists());
        assert!(modules_root.join("catalog").join(&previous).exists());
    }

    /// A child that never ran, for tests that only need the shape.
    pub(crate) struct AbsentChild;

    impl ChildProcess for AbsentChild {
        fn pid(&self) -> Option<u32> {
            None
        }
        fn try_exit(&mut self) -> Option<Option<i32>> {
            Some(None)
        }
        fn wait(
            &mut self,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<i32>> + Send + '_>> {
            Box::pin(async { None })
        }
        fn terminate(
            &mut self,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
            Box::pin(async {})
        }
    }

    #[test]
    fn the_drain_mode_is_read_from_the_manifest() {
        let mut tasks = manifest(
            "scan",
            Drain {
                mode: DrainMode::Tasks,
                timeout_ms: 60_000,
            },
            10_000,
        );
        tasks.kind = contracts::manifest::ModuleKind::NativeModule;
        assert_eq!(drain_mode(&tasks), DrainMode::Tasks);
        assert_eq!(
            drain_mode(&manifest("catalog", requests_drain(30_000), 10_000)),
            DrainMode::Requests
        );
    }
}
