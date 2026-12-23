//! Long-running tasks and their states, kept in `runtime.db`.
//!
//! Unfinished tasks live in memory, where progress is merged; everything a restart needs
//! (state, checkpoint, result) is written before the caller gets its answer.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use tokio::sync::broadcast;

use crate::http::lock;
use crate::ids::{iso8601, now_iso, now_ms, ulid};
use crate::runtime_db::{RuntimeDb, RuntimeDbError};

/// At most one progress write and one `task.updated` per task in this interval.
const PACE: Duration = Duration::from_secs(1);
const KEEP_FINISHED_MS: i64 = 30 * 24 * 60 * 60 * 1000;
const KEEP_NEWEST: u32 = 200;
/// The most tasks one listing returns.
pub const MAX_LIMIT: u32 = 1000;

/// Where a task is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    /// Created, not started.
    Queued,
    /// Its owner is working on it.
    Running,
    /// Its owner was asked to stop.
    Cancelling,
    /// Stopped on request.
    Cancelled,
    /// Finished.
    Done,
    /// Finished with an error.
    Failed,
    /// Its owner's process ended; the next one decides what happens.
    Interrupted,
}

impl TaskState {
    const ALL: [TaskState; 7] = [
        TaskState::Queued,
        TaskState::Running,
        TaskState::Cancelling,
        TaskState::Cancelled,
        TaskState::Done,
        TaskState::Failed,
        TaskState::Interrupted,
    ];

    /// The wire spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            TaskState::Queued => "queued",
            TaskState::Running => "running",
            TaskState::Cancelling => "cancelling",
            TaskState::Cancelled => "cancelled",
            TaskState::Done => "done",
            TaskState::Failed => "failed",
            TaskState::Interrupted => "interrupted",
        }
    }

    /// Reads the wire spelling.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|state| state.as_str() == text)
    }

    /// Whether nothing can change any more.
    #[must_use]
    pub fn is_finished(self) -> bool {
        matches!(
            self,
            TaskState::Cancelled | TaskState::Done | TaskState::Failed
        )
    }

    /// Whether the owner may report `next` while the task is in `self`.
    fn may_become(self, next: TaskState) -> bool {
        match next {
            TaskState::Queued => self == TaskState::Queued,
            TaskState::Interrupted => self != TaskState::Queued,
            _ => true,
        }
    }
}

/// A task as `/internal/tasks` shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Task {
    /// ULID.
    pub id: String,
    /// `scan`, `scrape`, `backup`, …
    pub kind: String,
    /// What it works on, for example `library:/media/anime`.
    pub scope: String,
    /// The module that created it and runs it.
    pub owner: String,
    /// `manual`, `watcher`, …
    pub trigger: String,
    /// Current state.
    pub state: TaskState,
    /// Somebody asked for it to stop.
    pub cancel_requested: bool,
    /// Owner-defined progress.
    pub progress: Value,
    /// Owner-defined resume point.
    pub checkpoint: Value,
    /// Owner-defined parameters.
    pub payload: Value,
    /// Owner-defined outcome.
    pub result: Value,
    /// Why it failed.
    pub error: Value,
    /// Creation time.
    pub created_at: String,
    /// Time of the last change.
    pub updated_at: String,
    /// When it reached a final state.
    pub finished_at: Option<String>,
}

impl Task {
    /// The object browsers see: without the owner's private fields.
    #[must_use]
    pub fn public(&self) -> Value {
        let mut task = serde_json::to_value(self).unwrap_or_default();
        if let Some(fields) = task.as_object_mut() {
            fields.shift_remove("checkpoint");
            fields.shift_remove("payload");
        }
        task
    }
}

/// `POST /internal/tasks`.
#[derive(Debug, Clone, Deserialize)]
pub struct NewTask {
    /// See [`Task::kind`].
    pub kind: String,
    /// See [`Task::scope`].
    pub scope: String,
    /// See [`Task::trigger`].
    pub trigger: String,
    /// See [`Task::payload`].
    #[serde(default)]
    pub payload: Value,
}

/// `PATCH /internal/tasks/{id}`. An absent field stays as it is; `null` clears it.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskPatch {
    /// The new state.
    #[serde(default)]
    pub state: Option<TaskState>,
    /// The new progress.
    #[serde(default, deserialize_with = "present")]
    pub progress: Option<Value>,
    /// The new resume point.
    #[serde(default, deserialize_with = "present")]
    pub checkpoint: Option<Value>,
    /// The outcome.
    #[serde(default, deserialize_with = "present")]
    pub result: Option<Value>,
    /// The failure.
    #[serde(default, deserialize_with = "present")]
    pub error: Option<Value>,
}

/// Tells an explicit `null` from a missing field.
fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

/// Which tasks to list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskFilter {
    /// Only this kind.
    pub kind: Option<String>,
    /// Only this scope.
    pub scope: Option<String>,
    /// Only this module's.
    pub owner: Option<String>,
    /// Only in this state.
    pub state: Option<TaskState>,
    /// Only unfinished ones.
    pub active: bool,
    /// At most this many.
    pub limit: u32,
}

impl Default for TaskFilter {
    fn default() -> Self {
        Self {
            kind: None,
            scope: None,
            owner: None,
            state: None,
            active: false,
            limit: 100,
        }
    }
}

/// Why a task operation was refused.
#[derive(Debug)]
pub enum TaskError {
    /// No such task.
    NotFound,
    /// Only the owner may report on a task.
    NotOwner,
    /// The task already reached a final state.
    Finished,
    /// The state machine has no such step.
    BadTransition(TaskState, TaskState),
    /// `runtime.db` refused.
    Store(RuntimeDbError),
}

impl From<RuntimeDbError> for TaskError {
    fn from(error: RuntimeDbError) -> Self {
        TaskError::Store(error)
    }
}

#[derive(Debug)]
struct Live {
    task: Task,
    /// The generation that last reported on it.
    generation: u64,
    /// When progress was last written and announced.
    settled: Option<Instant>,
    /// A delayed write and announcement is on its way.
    scheduled: bool,
    /// Memory is ahead of `runtime.db`.
    unsaved: bool,
}

#[derive(Debug)]
struct Inner {
    runtime: Arc<Mutex<RuntimeDb>>,
    /// Taken before `runtime`, never the other way round.
    live: Mutex<HashMap<String, Live>>,
    updates: broadcast::Sender<Value>,
}

/// The task service.
#[derive(Debug, Clone)]
pub struct Tasks {
    inner: Arc<Inner>,
}

impl Tasks {
    /// Loads what an earlier run left unfinished, as `interrupted`.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError`] when the table cannot be read or written.
    pub fn open(runtime: Arc<Mutex<RuntimeDb>>) -> Result<Self, RuntimeDbError> {
        let mut live = HashMap::new();
        {
            let runtime = lock(&runtime);
            prune(&runtime)?;
            let unfinished = TaskFilter {
                active: true,
                limit: u32::MAX,
                ..TaskFilter::default()
            };
            for mut task in runtime.tasks(&unfinished)? {
                if task.state != TaskState::Interrupted {
                    task.state = TaskState::Interrupted;
                    task.updated_at = now_iso();
                    runtime.save_task(&task)?;
                }
                live.insert(task.id.clone(), Live::new(task, 0));
            }
        }
        Ok(Self {
            inner: Arc::new(Inner {
                runtime,
                live: Mutex::new(live),
                updates: broadcast::channel(256).0,
            }),
        })
    }

    /// Follows public task objects as they change.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<Value> {
        self.inner.updates.subscribe()
    }

    /// Creates a task, or returns the unfinished one with the same kind and scope.
    /// The flag says which.
    ///
    /// # Errors
    ///
    /// [`TaskError::Store`].
    pub fn create(
        &self,
        owner: &str,
        generation: u64,
        new: NewTask,
    ) -> Result<(Task, bool), TaskError> {
        let mut live = lock(&self.inner.live);
        let same = |entry: &&Live| {
            !entry.task.state.is_finished()
                && entry.task.kind == new.kind
                && entry.task.scope == new.scope
        };
        if let Some(entry) = live.values().find(same) {
            return Ok((entry.task.clone(), false));
        }
        let now = now_iso();
        let task = Task {
            id: ulid(),
            kind: new.kind,
            scope: new.scope,
            owner: owner.to_string(),
            trigger: new.trigger,
            state: TaskState::Queued,
            cancel_requested: false,
            progress: Value::Null,
            checkpoint: Value::Null,
            payload: new.payload,
            result: Value::Null,
            error: Value::Null,
            created_at: now.clone(),
            updated_at: now,
            finished_at: None,
        };
        lock(&self.inner.runtime).save_task(&task)?;
        let entry = live
            .entry(task.id.clone())
            .or_insert_with(|| Live::new(task.clone(), generation));
        self.settle_or_schedule(entry);
        Ok((task, true))
    }

    /// Applies the owner's report and returns the whole task, `cancel_requested` included.
    ///
    /// # Errors
    ///
    /// [`TaskError`]; the task is then unchanged.
    pub fn patch(
        &self,
        caller: &str,
        generation: u64,
        id: &str,
        patch: TaskPatch,
    ) -> Result<Task, TaskError> {
        let mut live = lock(&self.inner.live);
        let Some(entry) = live
            .get_mut(id)
            .filter(|entry| !entry.task.state.is_finished())
        else {
            let finished = lock(&self.inner.runtime).task(id)?;
            return Err(match finished {
                None => TaskError::NotFound,
                Some(task) if task.owner != caller => TaskError::NotOwner,
                Some(_) => TaskError::Finished,
            });
        };
        if entry.task.owner != caller {
            return Err(TaskError::NotOwner);
        }
        let mut next = entry.task.clone();
        if let Some(state) = patch.state {
            if !next.state.may_become(state) {
                return Err(TaskError::BadTransition(next.state, state));
            }
            next.state = state;
            match state {
                TaskState::Cancelling => next.cancel_requested = true,
                // "Still running" does not take a cancellation back.
                TaskState::Running if next.cancel_requested => next.state = TaskState::Cancelling,
                _ => {}
            }
        }
        let must_store = patch.state.is_some()
            || patch.checkpoint.is_some()
            || patch.result.is_some()
            || patch.error.is_some();
        for (field, value) in [
            (&mut next.progress, patch.progress),
            (&mut next.checkpoint, patch.checkpoint),
            (&mut next.result, patch.result),
            (&mut next.error, patch.error),
        ] {
            if let Some(value) = value {
                *field = value;
            }
        }
        self.commit(entry, next, must_store)?;
        entry.generation = generation;
        Ok(entry.task.clone())
    }

    /// Asks for a task to stop. A finished task is returned unchanged.
    ///
    /// # Errors
    ///
    /// [`TaskError::NotFound`] or [`TaskError::Store`].
    pub fn cancel(&self, id: &str) -> Result<Task, TaskError> {
        let mut live = lock(&self.inner.live);
        let Some(entry) = live.get_mut(id) else {
            let finished = lock(&self.inner.runtime).task(id)?;
            return finished.ok_or(TaskError::NotFound);
        };
        let mut next = entry.task.clone();
        let asked_before = next.cancel_requested && next.state != TaskState::Interrupted;
        if asked_before || next.state.is_finished() {
            return Ok(next);
        }
        next.cancel_requested = true;
        next.state = match next.state {
            TaskState::Running => TaskState::Cancelling,
            // Nobody is working on it, so nobody would ever confirm.
            TaskState::Interrupted => TaskState::Cancelled,
            other => other,
        };
        self.commit(entry, next, true)?;
        Ok(entry.task.clone())
    }

    /// One task.
    ///
    /// # Errors
    ///
    /// [`TaskError::NotFound`] or [`TaskError::Store`].
    pub fn get(&self, id: &str) -> Result<Task, TaskError> {
        if let Some(entry) = lock(&self.inner.live).get(id) {
            return Ok(entry.task.clone());
        }
        let stored = lock(&self.inner.runtime).task(id)?;
        stored.ok_or(TaskError::NotFound)
    }

    /// Tasks newest first, with progress as fresh as the last report.
    ///
    /// # Errors
    ///
    /// [`TaskError::Store`].
    pub fn list(&self, filter: &TaskFilter) -> Result<Vec<Task>, TaskError> {
        let live = lock(&self.inner.live);
        let mut tasks = lock(&self.inner.runtime).tasks(filter)?;
        for task in &mut tasks {
            if let Some(entry) = live.get(&task.id) {
                *task = entry.task.clone();
            }
        }
        Ok(tasks)
    }

    /// The process of `owner`'s `generation` is gone: nobody works on its tasks any more.
    pub fn interrupt(&self, owner: &str, generation: u64) {
        let mut live = lock(&self.inner.live);
        for entry in live.values_mut() {
            let task = &entry.task;
            let orphaned = task.owner == owner
                && entry.generation <= generation
                && !task.state.is_finished()
                && task.state != TaskState::Interrupted;
            if orphaned {
                let mut next = task.clone();
                next.state = TaskState::Interrupted;
                if let Err(error) = self.commit(entry, next, true) {
                    crate::logs::say(
                        crate::logs::LogLevel::Error,
                        &format!("无法把任务标记为中断：{error:?}"),
                    );
                }
            }
        }
    }

    /// A backup replaced the library. Checkpoints and parameters name movies by ids that may
    /// now belong to others, so scans and scrapes end for good, interrupted ones included.
    ///
    /// # Errors
    ///
    /// [`TaskError::Store`].
    pub fn library_replaced(&self) -> Result<(), TaskError> {
        let mut live = lock(&self.inner.live);
        for entry in live.values_mut() {
            let task = &entry.task;
            if task.state.is_finished() || !matches!(task.kind.as_str(), "scan" | "scrape") {
                continue;
            }
            let mut next = task.clone();
            next.state = TaskState::Failed;
            next.error = serde_json::json!({
                "code": "database_restored",
                "detail": "已从备份恢复数据，任务已中断",
            });
            self.commit(entry, next, true)?;
        }
        Ok(())
    }

    /// Makes `next` the current version, on disk first when a restart would need it.
    fn commit(&self, entry: &mut Live, mut next: Task, store: bool) -> Result<(), TaskError> {
        next.updated_at = now_iso();
        if next.state.is_finished() {
            next.finished_at = Some(next.updated_at.clone());
        }
        if store {
            let runtime = lock(&self.inner.runtime);
            runtime.save_task(&next)?;
            if next.state.is_finished() {
                let _ = prune(&runtime);
            }
        }
        entry.unsaved = !store;
        entry.task = next;
        self.settle_or_schedule(entry);
        Ok(())
    }

    /// Writes and announces now, or once the pace allows it.
    fn settle_or_schedule(&self, entry: &mut Live) {
        if entry.scheduled {
            return;
        }
        let since = entry.settled.map(|settled| settled.elapsed());
        let wait = since.map_or(Duration::ZERO, |since| PACE.saturating_sub(since));
        if wait.is_zero() {
            self.settle(entry);
        } else {
            entry.scheduled = true;
        }
        // A finished task leaves memory through the same path, after its last announcement.
        if entry.scheduled || entry.task.state.is_finished() {
            let (tasks, id) = (self.clone(), entry.task.id.clone());
            tokio::spawn(async move {
                tokio::time::sleep(wait).await;
                tasks.settle_later(&id);
            });
        }
    }

    fn settle_later(&self, id: &str) {
        let mut live = lock(&self.inner.live);
        let Some(entry) = live.get_mut(id) else {
            return;
        };
        if std::mem::take(&mut entry.scheduled) {
            self.settle(entry);
        }
        if entry.task.state.is_finished() {
            live.remove(id);
        }
    }

    fn settle(&self, entry: &mut Live) {
        entry.settled = Some(Instant::now());
        if std::mem::take(&mut entry.unsaved) {
            // This is progress only; if the write fails, the next report brings it again.
            let _ = lock(&self.inner.runtime).save_task(&entry.task);
        }
        let _ = self.inner.updates.send(entry.task.public());
    }
}

impl Live {
    fn new(task: Task, generation: u64) -> Self {
        Self {
            task,
            generation,
            settled: None,
            scheduled: false,
            unsaved: false,
        }
    }
}

fn prune(runtime: &RuntimeDb) -> Result<usize, RuntimeDbError> {
    runtime.prune_tasks(&iso8601(now_ms() - KEEP_FINISHED_MS), KEEP_NEWEST)
}

#[cfg(test)]
mod tests;
