//! Starts, watches, restarts and stops the module processes.
//!
//! A command holds the module's `turn` from its first to its last effect, so an old process
//! is gone before the next one starts. Everything a process reports later (its exit, a probe,
//! a retry) carries its generation and is dropped once that generation is over.

mod output;
mod process;
mod record;
mod spec;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use contracts::manifest::ModuleManifest;
use tokio::sync::{watch, Mutex, OwnedMutexGuard};

use crate::identity::RootKey;
use crate::lifecycle::{
    backoff_for, FailureWindow, ModuleState, Policy, ReadinessStreak, DRAIN_KILL_GRACE,
    FAILURE_WINDOW,
};
use process::{Exit, Process};
use record::Off;
use spec::SpawnPlan;

pub use record::{Recorder, StateChange};
pub use spec::{HostPaths, ModuleSpec};

/// How often a running module is asked whether it is ready.
const READY_PROBE_INTERVAL: Duration = Duration::from_secs(2);
/// How often one that is starting is asked.
const STARTING_PROBE_INTERVAL: Duration = Duration::from_millis(150);
/// How long the answer may take.
const READY_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// `docker stop` kills the container after ten seconds. Everything must be gone before.
const SHUTDOWN_LIMIT: Duration = Duration::from_millis(8_800);
/// What is left of the limit for collecting a process that had to be killed.
const COLLECT: Duration = Duration::from_millis(200);
/// The gateway finishes the responses it is sending, for five seconds at most.
const GATEWAY_GRACE: Duration = Duration::from_secs(6);
/// `storaged` finishes the writes it has accepted, for seven seconds at most (`DRAIN`).
const STORAGED_GRACE: Duration = Duration::from_secs(8);

/// Shown while `storaged` brings back the library an unfinished restore was replacing.
pub(crate) const RESTORING: &str = "正在恢复数据：上次的备份恢复没有完成，正在还原到恢复之前的数据";

/// What a supervised module looks like from outside.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleStatus {
    /// Module id.
    pub id: String,
    /// The manifest's `kind`.
    pub kind: String,
    /// The manifest's version.
    pub version: String,
    /// Lifecycle state.
    pub state: ModuleState,
    /// Current generation, 0 before the first start.
    pub generation: u64,
    /// What went wrong last, until the module is ready again.
    pub last_error: Option<String>,
    /// Whether it failed so often that somebody has to enable it.
    pub needs_operator: bool,
    /// Whether it failed that often in the last minute. Core services are still retried.
    pub keeps_failing: bool,
    /// Ids of its routes.
    pub routes: Vec<String>,
}

/// Why a command was not carried out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SupervisorError {
    /// No such module.
    Unknown(String),
    /// The module failed too often and has to be enabled first.
    Disabled(String),
    /// A core service cannot be switched off.
    Core(String),
    /// Its process could not be started.
    Start {
        /// Module id.
        module: String,
        /// The reason.
        detail: String,
    },
    /// The host is stopping.
    Stopping,
}

impl std::fmt::Display for SupervisorError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unknown(module) => write!(formatter, "没有名为 {module} 的模块"),
            Self::Disabled(module) => write!(formatter, "{module} 因反复失败已停用，请先启用"),
            Self::Core(module) => write!(formatter, "{module} 是内置核心服务，不能停用"),
            Self::Start { module, detail } => write!(formatter, "{module} 无法启动：{detail}"),
            Self::Stopping => formatter.write_str("服务正在停止"),
        }
    }
}

impl std::error::Error for SupervisorError {}

/// What an operator can ask for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Starts the module unless it runs, and lets one that failed too often try again.
    Enable {
        /// Module id.
        module: String,
    },
    /// Stops the module, also across restarts of the host.
    Disable {
        /// Module id.
        module: String,
    },
    /// Stops the module and starts it again.
    Restart {
        /// Module id.
        module: String,
    },
}

#[derive(Debug)]
struct Slot {
    spec: ModuleSpec,
    state: ModuleState,
    generation: u64,
    streak: ReadinessStreak,
    failures: FailureWindow,
    /// Selects the pause before the next attempt.
    consecutive_failures: u32,
    last_error: Option<String>,
    process: Option<Process>,
    started_at: Option<Instant>,
    turn: Arc<Mutex<()>>,
}

impl Slot {
    fn new(spec: ModuleSpec, generation: u64) -> Self {
        Self {
            spec,
            state: ModuleState::Stopped,
            generation,
            streak: ReadinessStreak::new(),
            failures: FailureWindow::new(),
            consecutive_failures: 0,
            last_error: None,
            process: None,
            started_at: None,
            turn: Arc::default(),
        }
    }

    /// Longer after each of the first failures in a row: a slow machine must not end up
    /// without the module, as one that crashes does.
    fn ready_timeout(&self) -> Duration {
        let limit = u64::from(self.spec.manifest.health.ready_timeout_ms);
        Duration::from_millis(limit << self.consecutive_failures.min(2))
    }

    fn has_run_for(&self, time: Duration) -> bool {
        self.started_at.is_some_and(|at| at.elapsed() >= time)
    }

    fn status(&self) -> ModuleStatus {
        let manifest = &self.spec.manifest;
        ModuleStatus {
            id: manifest.id.clone(),
            kind: manifest.kind.as_str().to_string(),
            version: manifest.version.clone(),
            state: self.state,
            generation: self.generation,
            last_error: self.last_error.clone(),
            needs_operator: self.state.needs_operator(),
            keeps_failing: self.state != ModuleState::Ready && self.failures.tripped(),
            routes: manifest.routes.iter().map(|r| r.id.clone()).collect(),
        }
    }
}

/// The supervisor. Clones share one state; dropping the last one kills every process.
#[derive(Debug, Clone)]
pub struct Supervisor {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    slots: Mutex<BTreeMap<String, Slot>>,
    paths: HostPaths,
    root: RootKey,
    /// Counts state and generation changes.
    revision: watch::Sender<u64>,
    recorder: Mutex<Recorder>,
    probing: bool,
    /// Set for good once the host stops: nothing may start any more.
    closing: AtomicBool,
}

impl Supervisor {
    /// A supervisor without modules.
    #[must_use]
    pub fn new(paths: HostPaths, root: RootKey) -> Self {
        Self::build(paths, root, true)
    }

    /// One that never asks a module whether it is ready, for stand-ins that cannot answer.
    /// [`Supervisor::record_ready_probe`] takes the answers instead.
    #[must_use]
    pub fn without_probes(paths: HostPaths, root: RootKey) -> Self {
        Self::build(paths, root, false)
    }

    fn build(paths: HostPaths, root: RootKey, probing: bool) -> Self {
        Self {
            inner: Arc::new(Inner {
                slots: Mutex::default(),
                paths,
                root,
                revision: watch::Sender::new(1),
                recorder: Mutex::default(),
                probing,
                closing: AtomicBool::new(false),
            }),
        }
    }

    /// Sets where transitions and output go.
    pub async fn install_recorder(&self, recorder: Recorder) {
        *self.inner.recorder.lock().await = recorder;
    }

    /// The paths the host hands to children.
    #[must_use]
    pub fn paths(&self) -> &HostPaths {
        &self.inner.paths
    }

    /// The key every internal token derives from.
    #[must_use]
    pub fn root_key(&self) -> &RootKey {
        &self.inner.root
    }

    /// Follows the change counter, starting at 1.
    #[must_use]
    pub fn watch_revision(&self) -> watch::Receiver<u64> {
        self.inner.revision.subscribe()
    }

    /// Every module, ordered by id.
    pub async fn statuses(&self) -> Vec<ModuleStatus> {
        let slots = self.inner.slots.lock().await;
        slots.values().map(Slot::status).collect()
    }

    /// One module.
    pub async fn status(&self, module: &str) -> Option<ModuleStatus> {
        self.look(module, Slot::status).await
    }

    /// The generation `module` is on. Waits out a start in progress, so a child that calls
    /// back at once is already known.
    pub async fn generation_of(&self, module: &str) -> Option<u64> {
        let generation = self.look(module, |slot| slot.generation).await;
        generation.filter(|generation| *generation > 0)
    }

    /// What `module` was declared with.
    pub async fn spec(&self, module: &str) -> Option<ModuleSpec> {
        self.look(module, |slot| slot.spec.clone()).await
    }

    /// The manifest `module` was declared with.
    pub async fn manifest(&self, module: &str) -> Option<ModuleManifest> {
        self.look(module, |slot| slot.spec.manifest.clone()).await
    }

    /// The pid of `module`'s process.
    pub async fn process_pid(&self, module: &str) -> Option<u32> {
        self.look(module, |slot| slot.process.as_ref().map(Process::pid))
            .await?
    }

    async fn look<T>(&self, module: &str, read: impl FnOnce(&Slot) -> T) -> Option<T> {
        self.inner.slots.lock().await.get(module).map(read)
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
        let last = self.inner.recorder.lock().await.last_generation(spec.id());
        slots.insert(spec.id().to_string(), Slot::new(spec, last));
    }

    /// Stops a module and forgets it.
    pub async fn remove(&self, module: &str) {
        let (this, module) = (self.clone(), module.to_string());
        finish(async move {
            let Ok(_turn) = this.turn(&module).await else {
                return;
            };
            this.halt(&module, DRAIN_KILL_GRACE).await;
            this.inner.slots.lock().await.remove(&module);
            this.set_off(&module, None).await;
            this.inner.revision.send_modify(|revision| *revision += 1);
        })
        .await;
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

    /// Starts a module when the host starts, unless it was switched off or this version of
    /// it failed too often.
    ///
    /// # Errors
    ///
    /// As [`Supervisor::apply_command`].
    pub async fn resume(&self, module: &str) -> Result<(), SupervisorError> {
        let off = self.inner.recorder.lock().await.off(module);
        let mut slots = self.inner.slots.lock().await;
        let Some(slot) = slots.get_mut(module) else {
            return Err(SupervisorError::Unknown(module.to_string()));
        };
        if slot.spec.policy == Policy::Supervised {
            match off {
                Some(Off::Operator) => return Ok(()),
                Some(Off::Breaker(version)) if version == slot.spec.manifest.version => {
                    let reason = "上次运行时反复失败，已停用".to_string();
                    slot.last_error = Some(reason.clone());
                    self.change(slot, ModuleState::Disabled, Some(reason)).await;
                    return Ok(());
                }
                _ => {}
            }
        }
        drop(slots);
        self.start(module).await.map(drop)
    }

    /// The modules somebody switched off.
    pub(crate) async fn switched_off(&self) -> Vec<String> {
        self.inner.recorder.lock().await.switched_off()
    }

    /// Lets modules that failed too often in an earlier run start again.
    pub(crate) async fn forget_failures(&self) {
        self.inner.recorder.lock().await.forget_failures();
    }

    /// Short for [`Command::Enable`].
    ///
    /// # Errors
    ///
    /// As [`Supervisor::apply_command`].
    pub async fn start(&self, module: &str) -> Result<u64, SupervisorError> {
        let module = module.to_string();
        self.apply_command(Command::Enable { module }).await
    }

    /// Carries out `command`, also when the caller stops waiting. Returns the generation.
    ///
    /// # Errors
    ///
    /// [`SupervisorError`]. A module that could not be started is tried again later.
    pub async fn apply_command(&self, command: Command) -> Result<u64, SupervisorError> {
        let this = self.clone();
        finish(async move {
            match command {
                Command::Enable { module } => this.enable(&module).await,
                Command::Disable { module } => this.disable(&module).await,
                Command::Restart { module } => this.restart(&module).await,
            }
        })
        .await
    }

    async fn enable(&self, module: &str) -> Result<u64, SupervisorError> {
        let _turn = self.turn(module).await?;
        self.set_off(module, None).await;
        if let Some(slot) = self.inner.slots.lock().await.get_mut(module) {
            if slot.state.is_running() {
                return Ok(slot.generation);
            }
            if slot.state == ModuleState::Disabled {
                slot.failures.reset();
                slot.consecutive_failures = 0;
            }
        }
        self.launch(module).await
    }

    async fn disable(&self, module: &str) -> Result<u64, SupervisorError> {
        let _turn = self.turn(module).await?;
        if self.look(module, |slot| slot.spec.policy).await == Some(Policy::CoreService) {
            return Err(SupervisorError::Core(module.to_string()));
        }
        self.set_off(module, Some(Off::Operator)).await;
        self.halt(module, DRAIN_KILL_GRACE).await;
        Ok(self.generation_of(module).await.unwrap_or_default())
    }

    async fn restart(&self, module: &str) -> Result<u64, SupervisorError> {
        let _turn = self.turn(module).await?;
        if self.look(module, |slot| slot.state).await == Some(ModuleState::Disabled) {
            return Err(SupervisorError::Disabled(module.to_string()));
        }
        self.set_off(module, None).await;
        self.halt(module, grace_of(module)).await;
        self.launch(module).await
    }

    /// Waits for the commands before this one.
    async fn turn(&self, module: &str) -> Result<OwnedMutexGuard<()>, SupervisorError> {
        let turn = self.look(module, |slot| Arc::clone(&slot.turn)).await;
        let turn = turn.ok_or_else(|| SupervisorError::Unknown(module.to_string()))?;
        Ok(turn.lock_owned().await)
    }

    /// Starts the next generation. The caller has the turn.
    async fn launch(&self, module: &str) -> Result<u64, SupervisorError> {
        // One that missed its start-up limit may still be on its way out.
        let leftover = match self.inner.slots.lock().await.get_mut(module) {
            Some(slot) => slot.process.take(),
            None => return Err(SupervisorError::Unknown(module.to_string())),
        };
        if let Some(leftover) = leftover {
            leftover.stop(DRAIN_KILL_GRACE).await;
        }
        let mut slots = self.inner.slots.lock().await;
        let Some(slot) = slots.get_mut(module) else {
            return Err(SupervisorError::Unknown(module.to_string()));
        };
        if self.inner.closing.load(Ordering::SeqCst) {
            return Err(SupervisorError::Stopping);
        }
        slot.generation += 1;
        slot.streak.reset();
        slot.started_at = None;
        let generation = slot.generation;
        match self.spawn(slot).await {
            Ok(process) => {
                let ended = process.ended();
                slot.process = Some(process);
                slot.started_at = Some(Instant::now());
                let restoring = self.restoring(slot).then(|| RESTORING.to_string());
                if restoring.is_some() {
                    slot.last_error.clone_from(&restoring);
                }
                let recorder = self.inner.recorder.lock().await;
                recorder.started(&slot.spec, generation);
                drop(recorder);
                self.change(slot, ModuleState::Starting, restoring).await;
                self.await_exit(module, generation, ended);
                if self.inner.probing {
                    self.probe(module, generation, slot.ready_timeout());
                }
                Ok(generation)
            }
            Err(detail) => {
                self.fail(slot, format!("无法启动：{detail}"), None).await;
                let module = module.to_string();
                Err(SupervisorError::Start { module, detail })
            }
        }
    }

    async fn spawn(&self, slot: &Slot) -> Result<Process, String> {
        let (id, generation) = (slot.spec.id(), slot.generation);
        let run_root = &self.inner.paths.run_root;
        std::fs::create_dir_all(run_root)
            .map_err(|error| format!("无法创建 {}：{error}", run_root.display()))?;
        crate::run_dir::private(&run_root.join(id))?;
        let plan = SpawnPlan::new(&slot.spec, generation, &self.inner.paths, &self.inner.root);
        let log = self.inner.recorder.lock().await.log.clone();
        Process::spawn(&plan, &format!("{id}@{generation}"), log)
            .map_err(|error| format!("{}：{error}", plan.program.display()))
    }

    /// Ends the module's process and waits until it is gone. The caller has the turn.
    async fn halt(&self, module: &str, grace: Duration) {
        let process = {
            let mut slots = self.inner.slots.lock().await;
            let Some(slot) = slots.get_mut(module) else {
                return;
            };
            if slot.state.is_running() {
                self.change(slot, ModuleState::Draining, None).await;
            }
            slot.process.take()
        };
        let exit = match process {
            Some(process) => Some(process.stop(grace).await),
            None => None,
        };
        let mut slots = self.inner.slots.lock().await;
        let Some(slot) = slots.get_mut(module) else {
            return;
        };
        slot.streak.reset();
        slot.consecutive_failures = 0;
        slot.last_error = None;
        if exit.is_some() {
            self.clean_up(slot);
        }
        if slot.state != ModuleState::Stopped {
            let change = self.change(slot, ModuleState::Stopped, None).await;
            let recorder = self.inner.recorder.lock().await;
            recorder.ended(&change, exit.and_then(|exit| exit.code));
        }
    }

    /// Stops every module for good: the gateway first, so that nothing new arrives, and
    /// `storaged` last, so that the others can still save.
    pub async fn shutdown(&self) {
        self.inner.closing.store(true, Ordering::SeqCst);
        let deadline = tokio::time::Instant::now() + SHUTDOWN_LIMIT;
        let orderly = async {
            self.halt_in_turn("gateway", GATEWAY_GRACE).await;
            let others: Vec<String> = {
                let slots = self.inner.slots.lock().await;
                let others = slots.keys().filter(|id| *id != "storaged");
                others.cloned().collect()
            };
            let halts = others
                .iter()
                .map(|id| self.halt_in_turn(id, DRAIN_KILL_GRACE));
            futures_util::future::join_all(halts).await;
            let rest = deadline.saturating_duration_since(tokio::time::Instant::now());
            self.halt_in_turn("storaged", rest.saturating_sub(COLLECT))
                .await;
        };
        let _ = tokio::time::timeout_at(deadline, orderly).await;
    }

    async fn halt_in_turn(&self, module: &str, grace: Duration) {
        if let Ok(_turn) = self.turn(module).await {
            let at_rest =
                |slot: &Slot| slot.state == ModuleState::Disabled && slot.process.is_none();
            if self.look(module, at_rest).await == Some(false) {
                self.halt(module, grace).await;
            }
        }
    }

    fn await_exit(
        &self,
        module: &str,
        generation: u64,
        ended: impl Future<Output = Exit> + Send + 'static,
    ) {
        let (inner, module) = (Arc::downgrade(&self.inner), module.to_string());
        tokio::spawn(async move {
            let exit = ended.await;
            if let Some(supervisor) = Self::upgrade(&inner) {
                supervisor.on_exit(&module, generation, exit).await;
            }
        });
    }

    async fn on_exit(&self, module: &str, generation: u64, exit: Exit) {
        let mut slots = self.inner.slots.lock().await;
        let Some(slot) = slots.get_mut(module) else {
            return;
        };
        // A command that took the process deals with its end.
        if slot.generation != generation || slot.process.take().is_none() {
            return;
        }
        self.clean_up(slot);
        if !slot.state.is_running() {
            // It was ended for missing its start-up limit, which has been dealt with.
            return;
        }
        if !self.restoring(slot) {
            self.fail(slot, exit.to_string(), exit.code).await;
        } else if slot.state == ModuleState::Starting {
            let reason = format!("还原恢复之前的数据时出错：{exit}");
            self.fail(slot, reason, exit.code).await;
        } else {
            // `storaged` leaves on purpose here, because only its next start can put the
            // old library back.
            let reason = Some(RESTORING.to_string());
            slot.last_error.clone_from(&reason);
            let change = self.change(slot, ModuleState::Crashloop, reason).await;
            self.inner.recorder.lock().await.ended(&change, exit.code);
            self.retry_after(module, generation, Duration::ZERO);
        }
    }

    /// Whether `storaged` has an unfinished restore to undo. The file is its marker for that.
    fn restoring(&self, slot: &Slot) -> bool {
        let mut undo = self.inner.paths.db_path.clone().into_os_string();
        undo.push(".restore-undo");
        slot.spec.id() == "storaged" && std::path::Path::new(&undo).exists()
    }

    /// The one way a failure is settled: counted, shown, and followed by either another
    /// attempt or none.
    async fn fail(&self, slot: &mut Slot, reason: String, code: Option<i32>) {
        if slot.has_run_for(FAILURE_WINDOW) {
            slot.consecutive_failures = 0;
        }
        slot.consecutive_failures += 1;
        slot.failures.record(Instant::now());
        slot.last_error = Some(reason.clone());
        let give_up = slot.failures.tripped() && slot.spec.policy.disables_on_breach();
        let next = if give_up {
            ModuleState::Disabled
        } else {
            ModuleState::Crashloop
        };
        let change = self.change(slot, next, Some(reason)).await;
        let recorder = self.inner.recorder.lock().await;
        recorder.ended(&change, code);
        if give_up {
            let version = slot.spec.manifest.version.clone();
            recorder.set_off(slot.spec.id(), Some(Off::Breaker(version)));
        } else {
            let pause = backoff_for(slot.consecutive_failures);
            self.retry_after(slot.spec.id(), slot.generation, pause);
        }
    }

    fn retry_after(&self, module: &str, generation: u64, pause: Duration) {
        let (inner, module) = (Arc::downgrade(&self.inner), module.to_string());
        tokio::spawn(async move {
            tokio::time::sleep(pause).await;
            let Some(supervisor) = Self::upgrade(&inner) else {
                return;
            };
            let Ok(_turn) = supervisor.turn(&module).await else {
                return;
            };
            let due =
                |slot: &Slot| slot.generation == generation && slot.state == ModuleState::Crashloop;
            if supervisor.look(&module, due).await == Some(true) {
                // A failure has been settled like any other.
                let _ = supervisor.launch(&module).await;
            }
        });
    }

    fn probe(&self, module: &str, generation: u64, ready_timeout: Duration) {
        let (inner, module) = (Arc::downgrade(&self.inner), module.to_string());
        let socket = self.inner.paths.socket_of(&module, generation);
        let token = self.inner.root.token(&module, generation);
        tokio::spawn(async move {
            let mut starting = true;
            loop {
                let (pause, limit) = if starting {
                    let limit = READY_PROBE_TIMEOUT.min(ready_timeout);
                    (STARTING_PROBE_INTERVAL, limit)
                } else {
                    (READY_PROBE_INTERVAL, READY_PROBE_TIMEOUT)
                };
                tokio::time::sleep(pause).await;
                let asked = crate::hotswap::process::probe_ready(&socket, &token);
                let answer = tokio::time::timeout(limit, asked).await;
                let healthy = matches!(answer, Ok(Ok(response)) if response.status == 200);
                let Some(supervisor) = Self::upgrade(&inner) else {
                    return;
                };
                let state = supervisor.record_ready_probe(&module, generation, healthy);
                match state.await {
                    Some(state) => starting = state == ModuleState::Starting,
                    None => return,
                }
            }
        });
    }

    /// Takes note of whether `generation` is ready, and returns the state that follows.
    /// `None` when that generation is over.
    pub async fn record_ready_probe(
        &self,
        module: &str,
        generation: u64,
        healthy: bool,
    ) -> Option<ModuleState> {
        use ModuleState::{Degraded, Ready, Starting};
        let mut slots = self.inner.slots.lock().await;
        let slot = slots.get_mut(module)?;
        if slot.generation != generation || !matches!(slot.state, Starting | Ready | Degraded) {
            return None;
        }
        if healthy {
            slot.streak.reset();
            slot.last_error = None;
            if slot.state != Ready {
                self.change(slot, Ready, None).await;
            }
        } else if slot.state == Starting {
            let limit = slot.ready_timeout();
            // Undoing a restore copies the whole library, which takes what it takes.
            if slot.has_run_for(limit) && !self.restoring(slot) {
                if let Some(process) = &slot.process {
                    process.begin_stop(DRAIN_KILL_GRACE);
                }
                let reason = format!("启动后 {} 秒仍未就绪", limit.as_secs_f32());
                self.fail(slot, reason, None).await;
                return None;
            }
        } else {
            slot.streak.fail();
            if slot.streak.is_degraded() && slot.state == Ready {
                let reason = format!("连续 {} 次没有通过就绪检查", slot.streak.failures());
                slot.last_error = Some(reason.clone());
                self.change(slot, Degraded, Some(reason)).await;
            }
        }
        Some(slot.state)
    }

    async fn change(&self, slot: &mut Slot, to: ModuleState, error: Option<String>) -> StateChange {
        let change = StateChange {
            module: slot.spec.id().to_string(),
            from: slot.state,
            to,
            generation: slot.generation,
            error,
        };
        slot.state = to;
        self.inner.recorder.lock().await.record(&change);
        self.inner.revision.send_modify(|revision| *revision += 1);
        change
    }

    async fn set_off(&self, module: &str, off: Option<Off>) {
        self.inner.recorder.lock().await.set_off(module, off);
    }

    /// Removes what a process that is gone left in the socket directory.
    fn clean_up(&self, slot: &Slot) {
        let socket = self.inner.paths.socket_of(slot.spec.id(), slot.generation);
        let _ = std::fs::remove_file(socket);
    }

    fn upgrade(inner: &Weak<Inner>) -> Option<Self> {
        inner.upgrade().map(|inner| Self { inner })
    }
}

fn grace_of(module: &str) -> Duration {
    match module {
        "gateway" => GATEWAY_GRACE,
        "storaged" => STORAGED_GRACE,
        _ => DRAIN_KILL_GRACE,
    }
}

/// Runs `work` to its end even if the caller goes away, which would leave a module half
/// stopped.
async fn finish<T: Send + 'static>(work: impl Future<Output = T> + Send + 'static) -> T {
    match tokio::spawn(work).await {
        Ok(result) => result,
        Err(error) => match error.try_into_panic() {
            Ok(panic) => std::panic::resume_unwind(panic),
            // The runtime is going down, and this caller with it.
            Err(_) => std::future::pending().await,
        },
    }
}
