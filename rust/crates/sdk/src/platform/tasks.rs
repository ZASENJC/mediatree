use std::collections::BTreeMap;
use std::fmt::Display;
use std::future::Future;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use axum::http::Method;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::watch;

use super::Host;
use crate::client::ClientError;
use crate::module::{ModuleHandle, TaskSummary};

const TASKS_PATH: &str = "/internal/tasks";
/// 进度最多每秒上报一次；没有新进度时用同一节拍查询取消请求。
const TICK: Duration = Duration::from_secs(1);
/// 热替换时旧代次比新代次晚退出，所以中断的任务要反复查，不能只查一次。
const ADOPT_INTERVAL: Duration = Duration::from_secs(5);
const FINAL_ATTEMPTS: u32 = 5;

/// 任务状态（03 §6）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    /// 已创建，还没开始。
    Queued,
    /// 正在执行。
    Running,
    /// 已请求取消，等模块停下。
    Cancelling,
    /// 已取消。
    Cancelled,
    /// 成功结束。
    Done,
    /// 失败。
    Failed,
    /// 执行它的进程退出了，等待续跑。
    Interrupted,
}

impl TaskState {
    /// 接口里的写法。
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

    /// 本进程是否还在执行它。
    fn is_live(self) -> bool {
        matches!(
            self,
            TaskState::Queued | TaskState::Running | TaskState::Cancelling
        )
    }
}

/// host 保存的任务对象。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Task {
    /// ULID。
    pub id: String,
    /// `scan`、`scrape`、`backup` 等。
    pub kind: String,
    /// 任务的对象，例如 `library:/media/anime`。
    pub scope: String,
    /// 执行它的模块。
    #[serde(default)]
    pub owner: String,
    /// 触发来源，例如 `manual`、`watcher`。
    #[serde(default)]
    pub trigger: String,
    /// 当前状态。
    pub state: TaskState,
    /// 用户或模块请求了取消。
    #[serde(default)]
    pub cancel_requested: bool,
    /// 模块自定的进度对象。
    #[serde(default)]
    pub progress: Value,
    /// 模块自定的续跑位置。
    #[serde(default)]
    pub checkpoint: Value,
    /// 创建时给的参数。
    #[serde(default)]
    pub payload: Value,
    /// 成功结果。
    #[serde(default)]
    pub result: Value,
    /// 失败原因。
    #[serde(default)]
    pub error: Value,
    /// 创建时间。
    #[serde(default)]
    pub created_at: Value,
    /// 最近更新时间。
    #[serde(default)]
    pub updated_at: Value,
    /// 结束时间。
    #[serde(default)]
    pub finished_at: Value,
}

/// 新任务的参数。
#[derive(Debug, Clone, Serialize)]
pub struct NewTask {
    kind: String,
    scope: String,
    trigger: String,
    #[serde(skip_serializing_if = "Value::is_null")]
    payload: Value,
}

impl NewTask {
    /// 同一 `(kind, scope)` 同时只有一个未结束的任务。
    #[must_use]
    pub fn new(
        kind: impl Into<String>,
        scope: impl Into<String>,
        trigger: impl Into<String>,
    ) -> Self {
        Self {
            kind: kind.into(),
            scope: scope.into(),
            trigger: trigger.into(),
            payload: Value::Null,
        }
    }

    /// 续跑时需要的参数。不对外公开，但会落盘，不要放令牌或密码。
    #[must_use]
    pub fn payload(mut self, payload: Value) -> Self {
        self.payload = payload;
        self
    }
}

/// [`Tasks::start`] 的结果。
#[derive(Debug)]
pub enum Started {
    /// 新建了任务，由调用者执行。
    Created(TaskHandle),
    /// 同一 `(kind, scope)` 已有未结束的任务，不要重复执行。
    Existing(Box<Task>),
}

/// [`Tasks::list`] 的筛选条件，除 `owner` 外缺省即不限。
#[derive(Debug, Clone, Default)]
pub struct TaskQuery {
    /// 执行任务的模块，缺省为本模块。
    pub owner: Option<String>,
    /// 任务种类。
    pub kind: Option<String>,
    /// 任务对象。
    pub scope: Option<String>,
    /// 任务状态。
    pub state: Option<TaskState>,
    /// 只要未结束的。
    pub active: bool,
    /// 最多返回多少条。
    pub limit: Option<u32>,
}

impl TaskQuery {
    fn to_path(&self, default_owner: Option<&str>) -> String {
        let mut path = format!("{TASKS_PATH}?");
        let limit = self.limit.map(|limit| limit.to_string());
        for (name, value) in [
            ("kind", self.kind.as_deref()),
            ("scope", self.scope.as_deref()),
            ("owner", self.owner.as_deref().or(default_owner)),
            ("state", self.state.map(TaskState::as_str)),
            ("active", self.active.then_some("1")),
            ("limit", limit.as_deref()),
        ] {
            if let Some(value) = value {
                if !path.ends_with('?') {
                    path.push('&');
                }
                path.push_str(name);
                path.push('=');
                path.push_str(&crate::web::percent_encode(value));
            }
        }
        path
    }
}

type Live = Arc<Mutex<BTreeMap<String, Weak<TaskInner>>>>;

/// 任务接口。
#[derive(Debug, Clone)]
pub struct Tasks {
    host: Host,
    lifecycle: ModuleHandle,
    live: Live,
}

impl Tasks {
    pub(crate) fn new(host: Host, lifecycle: ModuleHandle) -> Self {
        Self {
            host,
            lifecycle,
            live: Live::default(),
        }
    }

    /// 创建任务并标记为 `running`。
    pub async fn start(&self, new: NewTask) -> Result<Started, ClientError> {
        #[derive(Deserialize)]
        struct Answer {
            created: Option<bool>,
            #[serde(flatten)]
            task: Task,
        }
        let answer: Answer = self
            .host
            .client()?
            .json(Method::POST, TASKS_PATH, Some(&new))
            .await?;
        if answer.created == Some(false) {
            return Ok(Started::Existing(Box::new(answer.task)));
        }
        Ok(Started::Created(self.resume(&answer.task).await?))
    }

    /// 把 `queued` 或 `interrupted` 的任务标记为 `running` 并接手。
    pub async fn resume(&self, task: &Task) -> Result<TaskHandle, ClientError> {
        let task = self
            .patch(&task.id, &json!({ "state": TaskState::Running }))
            .await?;
        Ok(TaskHandle::attach(self.clone(), task))
    }

    /// 本模块的任务，新的在前。
    pub async fn list(&self, query: &TaskQuery) -> Result<Vec<Task>, ClientError> {
        self.fetch(&query.to_path(Some(self.lifecycle.module_id())))
            .await
    }

    /// 所有模块未结束的任务，`kind` 为空表示全部种类。
    pub async fn active(&self, kind: Option<&str>) -> Result<Vec<Task>, ClientError> {
        let query = TaskQuery {
            kind: kind.map(str::to_owned),
            active: true,
            ..TaskQuery::default()
        };
        self.fetch(&query.to_path(None)).await
    }

    /// 单个任务。
    pub async fn get(&self, id: &str) -> Result<Task, ClientError> {
        self.host.client()?.get(&format!("{TASKS_PATH}/{id}")).await
    }

    /// 请求取消。执行方从 [`TaskHandle::cancelled`] 得知。
    pub async fn cancel(&self, id: &str) -> Result<(), ClientError> {
        let path = format!("{TASKS_PATH}/{id}/cancel");
        self.host.client()?.post_json(&path, None).await?;
        Ok(())
    }

    /// 在后台接手本模块被中断的任务：立即查一次，之后每 5 秒查一次，直到开始排空。
    ///
    /// `handler` 收到已标记为 `running` 的句柄和中断前的任务对象。
    pub fn adopt_interrupted<F, Fut>(&self, kind: &str, handler: F)
    where
        F: Fn(TaskHandle, Task) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let tasks = self.clone();
        let query = TaskQuery {
            kind: Some(kind.to_owned()),
            state: Some(TaskState::Interrupted),
            ..TaskQuery::default()
        };
        tokio::spawn(async move {
            while !tasks.lifecycle.is_stopping() {
                for task in tasks.list(&query).await.unwrap_or_default() {
                    match tasks.resume(&task).await {
                        Ok(handle) => drop(tokio::spawn(handler(handle, task))),
                        Err(error) => {
                            tracing::warn!(task = %task.id, %error, "cannot resume a task");
                        }
                    }
                }
                tokio::select! {
                    () = tasks.lifecycle.stopping() => return,
                    () = tokio::time::sleep(ADOPT_INTERVAL) => {}
                }
            }
        });
    }

    /// 本进程正在执行的任务，供 `/internal/drain` 上报。
    pub(crate) fn live(&self) -> Vec<TaskSummary> {
        let live: Vec<_> = crate::lock(&self.live)
            .values()
            .filter_map(Weak::upgrade)
            .collect();
        live.iter()
            .map(|inner| {
                let task = crate::lock(&inner.task);
                let summary = TaskSummary::new(&task.id, &task.kind, task.state.as_str());
                if task.checkpoint.is_null() {
                    summary
                } else {
                    summary.with_checkpoint(task.checkpoint.clone())
                }
            })
            .collect()
    }

    /// 等正在收尾的任务写完最后状态，最多 `limit`。
    pub(crate) async fn wait_idle(&self, limit: Duration) {
        let idle = async {
            while !crate::lock(&self.live).is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        if tokio::time::timeout(limit, idle).await.is_err() {
            tracing::warn!("exiting with unfinished tasks; the host will mark them interrupted");
        }
    }

    async fn fetch(&self, path: &str) -> Result<Vec<Task>, ClientError> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Answer {
            Wrapped { tasks: Vec<Task> },
            Bare(Vec<Task>),
        }
        Ok(match self.host.client()?.get(path).await? {
            Answer::Wrapped { tasks } | Answer::Bare(tasks) => tasks,
        })
    }

    async fn patch(&self, id: &str, body: &Value) -> Result<Task, ClientError> {
        let path = format!("{TASKS_PATH}/{id}");
        self.host
            .client()?
            .json(Method::PATCH, &path, Some(body))
            .await
    }
}

/// 正在执行的任务。克隆后指向同一个任务。
#[derive(Debug, Clone)]
pub struct TaskHandle {
    inner: Arc<TaskInner>,
}

#[derive(Debug)]
struct TaskInner {
    id: String,
    tasks: Tasks,
    task: Mutex<Task>,
    pending: Mutex<Pending>,
    cancelled: watch::Sender<bool>,
    /// 串行化 PATCH，避免旧进度在终态之后到达。
    sending: tokio::sync::Mutex<()>,
}

/// 还没上报的内容，只留最新的一份。
#[derive(Debug, Default)]
struct Pending {
    progress: Option<Value>,
    checkpoint: Option<Value>,
}

impl Drop for TaskInner {
    fn drop(&mut self) {
        crate::lock(&self.tasks.live).remove(&self.id);
    }
}

impl TaskHandle {
    fn attach(tasks: Tasks, task: Task) -> Self {
        let inner = Arc::new(TaskInner {
            id: task.id.clone(),
            cancelled: watch::channel(task.cancel_requested).0,
            task: Mutex::new(task),
            pending: Mutex::default(),
            sending: tokio::sync::Mutex::new(()),
            tasks,
        });
        crate::lock(&inner.tasks.live).insert(inner.id.clone(), Arc::downgrade(&inner));
        tokio::spawn(pump(Arc::downgrade(&inner)));
        Self { inner }
    }

    /// 任务 id。
    #[must_use]
    pub fn id(&self) -> &str {
        &self.inner.id
    }

    /// 更新进度，立即返回。每秒最多上报一次，只报最新的一份。
    pub fn progress(&self, progress: Value) {
        crate::lock(&self.inner.pending).progress = Some(progress);
    }

    /// 保存续跑位置，连同最新进度立即落盘。
    ///
    /// host 暂时连不上时不报错：保留最新的一份，每秒重试。
    pub async fn checkpoint(&self, checkpoint: Value) {
        crate::lock(&self.inner.pending).checkpoint = Some(checkpoint);
        if let Err(error) = self.inner.send(json!({})).await {
            tracing::warn!(task = %self.id(), %error, "could not save a checkpoint yet");
        }
    }

    /// 有人请求取消时返回。
    pub async fn cancelled(&self) {
        let mut signal = self.inner.cancelled.subscribe();
        // 发送端在 `self.inner` 里，不会先消失。
        let _ = signal.wait_for(|cancelled| *cancelled).await;
    }

    /// 是否已请求取消。
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        *self.inner.cancelled.borrow()
    }

    /// 标记为 `done`。
    pub async fn finish(self, result: Value) -> Result<(), ClientError> {
        self.end(json!({ "state": TaskState::Done, "result": result }))
            .await
    }

    /// 标记为 `failed`。`error` 会显示给用户，用中文，不带路径以外的内部细节。
    pub async fn fail(self, error: impl Display) -> Result<(), ClientError> {
        self.end(json!({ "state": TaskState::Failed, "error": error.to_string() }))
            .await
    }

    /// 停下之后标记为 `cancelled`。
    pub async fn finish_cancelled(self) -> Result<(), ClientError> {
        self.end(json!({ "state": TaskState::Cancelled })).await
    }

    /// 交还给下一代次：标记为 `interrupted`，由它从检查点续跑。
    pub async fn interrupt(self) -> Result<(), ClientError> {
        self.end(json!({ "state": TaskState::Interrupted })).await
    }

    /// 执行 `work` 并写入结局：成功 `done`，出错 `failed`。
    ///
    /// 被取消或开始排空时丢弃 `work`，分别标记为 `cancelled` 和 `interrupted`。`work` 会停在
    /// 某个 `await` 上，所以每完成一段可续跑的工作就要先 [`TaskHandle::checkpoint`]。
    pub async fn run<F, Fut, E>(self, work: F)
    where
        F: FnOnce(TaskHandle) -> Fut,
        Fut: Future<Output = Result<Value, E>>,
        E: Display,
    {
        let lifecycle = self.inner.tasks.lifecycle.clone();
        let outcome = {
            let work = work(self.clone());
            tokio::select! {
                biased;
                () = self.cancelled() => None,
                () = lifecycle.stopping() => Some(None),
                result = work => Some(Some(result)),
            }
        };
        let id = self.id().to_owned();
        let written = match outcome {
            None => self.finish_cancelled().await,
            Some(None) => self.interrupt().await,
            Some(Some(Ok(result))) => self.finish(result).await,
            Some(Some(Err(error))) => {
                tracing::error!(task = %id, %error, "a task failed");
                self.fail(error).await
            }
        };
        if let Err(error) = written {
            tracing::warn!(task = %id, %error, "could not record how a task ended");
        }
    }

    async fn end(self, patch: Value) -> Result<(), ClientError> {
        let mut attempt = 1;
        loop {
            match self.inner.send(patch.clone()).await {
                Err(ClientError::Connect { .. } | ClientError::Timeout { .. })
                    if attempt < FINAL_ATTEMPTS =>
                {
                    tokio::time::sleep(Duration::from_millis(200) * attempt).await;
                    attempt += 1;
                }
                outcome => return outcome,
            }
        }
    }
}

impl TaskInner {
    /// 发送 PATCH，顺带捎上还没上报的进度和检查点。
    async fn send(&self, mut patch: Value) -> Result<(), ClientError> {
        let _order = self.sending.lock().await;
        let pending = std::mem::take(&mut *crate::lock(&self.pending));
        if let Some(progress) = &pending.progress {
            patch["progress"] = progress.clone();
        }
        if let Some(checkpoint) = &pending.checkpoint {
            patch["checkpoint"] = checkpoint.clone();
        }
        match self.tasks.patch(&self.id, &patch).await {
            Ok(task) => {
                self.accept(task);
                Ok(())
            }
            Err(error) => {
                if is_disowned(&error) {
                    self.cancelled.send_replace(true);
                }
                // 期间若有更新的内容就不覆盖它。
                let mut newer = crate::lock(&self.pending);
                newer.progress = newer.progress.take().or(pending.progress);
                newer.checkpoint = newer.checkpoint.take().or(pending.checkpoint);
                Err(error)
            }
        }
    }

    fn accept(&self, task: Task) {
        if task.cancel_requested || task.state == TaskState::Cancelling {
            self.cancelled.send_replace(true);
        }
        *crate::lock(&self.task) = task;
    }

    async fn tick(&self) -> Result<(), ClientError> {
        let has_news = {
            let pending = crate::lock(&self.pending);
            pending.progress.is_some() || pending.checkpoint.is_some()
        };
        if has_news {
            return self.send(json!({})).await;
        }
        let task = self.tasks.get(&self.id).await?;
        self.accept(task);
        Ok(())
    }
}

async fn pump(inner: Weak<TaskInner>) {
    let mut ticks = tokio::time::interval(TICK);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ticks.tick().await;
    loop {
        ticks.tick().await;
        let Some(inner) = inner.upgrade() else {
            return;
        };
        if !crate::lock(&inner.task).state.is_live() {
            return;
        }
        match inner.tick().await {
            Ok(()) => {}
            Err(error) if is_disowned(&error) => {
                inner.cancelled.send_replace(true);
                return;
            }
            Err(error) => tracing::debug!(task = %inner.id, %error, "task update failed"),
        }
    }
}

/// 任务已结束，或本进程已被新代次取代：执行方应当停下。
fn is_disowned(error: &ClientError) -> bool {
    error.is_stale_generation() || error.remote_code() == Some("task_finished")
}
