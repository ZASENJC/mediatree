//! Scans as host tasks: each library at most once at a time, and a few libraries at once.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use contracts::events::ScanCompletedData;
use mt_localmeta::DiskFs;
use sdk::{
    ClientError, DatabaseError, EventType, NewTask, Scope, Started, StorageError, Task, TaskHandle,
    TaskState,
};
use serde_json::{json, Value};
use tokio::sync::{watch, Semaphore};
use tokio::task::JoinError;

use crate::known::now;
use crate::run::{scan_library, ScanSummary};
use crate::service::Scan;
use crate::store::LeasedLibrary;
use crate::walk::Library;

pub(crate) const KIND: &str = "scan";
const LIBRARIES_AT_ONCE: usize = 3;
/// Scraping holds the same lease and may take hours; cancelling the task ends the wait.
const LEASE_WAIT: Duration = Duration::from_secs(24 * 3600);
/// Pauses before starting over after storaged went away or the lease was lost.
const RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(5),
    Duration::from_secs(15),
];
/// A scan interrupted more often than this probably crashes the process itself.
const MAX_RESUMES: u64 = 5;
const FOLLOW_INTERVAL: Duration = Duration::from_secs(2);
/// Pauses before the scans that follow because files were renamed meanwhile. The last one is
/// for all further scans of a library that never comes to rest.
const REST: [Duration; 4] = [
    Duration::ZERO,
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(60),
];

/// The unfinished scans this process knows of, by library.
#[derive(Debug)]
pub(crate) struct Jobs {
    slots: Semaphore,
    active: Mutex<HashMap<String, Active>>,
    /// How many scans in a row were outdated when they ended.
    restless: Mutex<HashMap<String, usize>>,
    /// Marked as changed when a restore replaced the database.
    database: watch::Sender<()>,
    /// Marked as changed when a library leaves `active`.
    left: watch::Sender<()>,
}

#[derive(Debug)]
struct Active {
    task_id: String,
    /// Something changed after the scan had started, so one more is needed.
    again: bool,
}

impl Default for Jobs {
    fn default() -> Self {
        Self {
            slots: Semaphore::new(LIBRARIES_AT_ONCE),
            active: Mutex::default(),
            restless: Mutex::default(),
            database: watch::Sender::default(),
            left: watch::Sender::default(),
        }
    }
}

impl Jobs {
    /// Has running scans start over: the ids they know may mean other movies now.
    pub(crate) fn database_restored(&self) {
        self.database.send_replace(());
    }

    /// Asks a scan known here to be followed by another one and returns its task.
    fn ask_again(&self, media_root: &str) -> Option<String> {
        let mut active = sdk::lock(&self.active);
        let scan = active.get_mut(media_root)?;
        scan.again = true;
        Some(scan.task_id.clone())
    }

    fn enter(&self, media_root: &str, task_id: &str, again: bool) {
        let scan = Active {
            task_id: task_id.to_owned(),
            again,
        };
        sdk::lock(&self.active).insert(media_root.to_owned(), scan);
    }

    /// Forgets a finished task; `true` when another scan was asked for meanwhile.
    fn leave(&self, media_root: &str, task_id: &str) -> bool {
        let mut active = sdk::lock(&self.active);
        let is_current = |scan: &Active| scan.task_id == task_id;
        if !active.get(media_root).is_some_and(is_current) {
            return false;
        }
        let again = active.remove(media_root).is_some_and(|scan| scan.again);
        self.left.send_replace(());
        again
    }

    /// Notes whether the library has changed during a scan, which asks for another one.
    fn note_outdated(&self, media_root: &str, is_outdated: bool) {
        let mut restless = sdk::lock(&self.restless);
        if is_outdated {
            *restless.entry(media_root.to_owned()).or_default() += 1;
            drop(restless);
            self.ask_again(media_root);
        } else {
            restless.remove(media_root);
        }
    }

    /// Waits before the scan that follows. Returns whether nobody has scanned meanwhile.
    async fn rest(&self, media_root: &str) -> bool {
        let scans = || sdk::lock(&self.restless).get(media_root).copied();
        let before = scans();
        let pause = before.map_or(0, |scans| scans.clamp(1, REST.len()) - 1);
        tokio::time::sleep(REST[pause]).await;
        scans() == before && !sdk::lock(&self.active).contains_key(media_root)
    }

    async fn left(&self, media_root: &str, task_id: &str) {
        let mut left = self.left.subscribe();
        let is_active = || {
            let active = sdk::lock(&self.active);
            let scan = active.get(media_root);
            scan.is_some_and(|scan| scan.task_id == task_id)
        };
        while is_active() {
            // The sender is part of `self`.
            let _ = left.changed().await;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Accepted {
    pub task_id: String,
    /// The library is being scanned already; it is scanned once more afterwards.
    pub queued: bool,
}

/// Why a scan failed. The text is shown to the user; the cause goes to the log.
#[derive(Debug)]
pub(crate) enum ScanError {
    Storage(StorageError),
    Database(DatabaseError),
    Walk(JoinError),
    Host(ClientError),
}

impl ScanError {
    /// For the log.
    pub(crate) fn cause(&self) -> String {
        match self {
            Self::Storage(error) => error.to_string(),
            Self::Database(error) => error.to_string(),
            Self::Walk(error) => error.to_string(),
            Self::Host(error) => error.to_string(),
        }
    }

    /// Starting over is always safe: rows are matched by path.
    fn is_temporary(&self) -> bool {
        matches!(
            self,
            Self::Storage(StorageError::Unavailable { .. } | StorageError::LeaseLost { .. })
                | Self::Host(_)
        )
    }
}

impl fmt::Display for ScanError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Storage(StorageError::Unavailable { .. }) => "数据库服务暂时不可用，请稍后重试",
            Self::Storage(StorageError::LeaseBusy { .. }) => "媒体库正在处理其他任务，请稍后再试",
            Self::Storage(StorageError::LeaseLost { .. }) => "扫描多次被打断，请重新扫描",
            Self::Storage(StorageError::Rejected { .. }) => "写入数据库失败，详情见日志",
            Self::Database(_) => "读取数据库失败，详情见日志",
            Self::Walk(_) => "读取媒体库时出现内部错误，详情见日志",
            Self::Host(_) => "扫描已完成，但没能通知刮削，请重新扫描",
        })
    }
}

impl From<StorageError> for ScanError {
    fn from(error: StorageError) -> Self {
        Self::Storage(error)
    }
}

impl From<DatabaseError> for ScanError {
    fn from(error: DatabaseError) -> Self {
        Self::Database(error)
    }
}

impl From<JoinError> for ScanError {
    fn from(error: JoinError) -> Self {
        Self::Walk(error)
    }
}

impl Scan {
    /// Starts a scan, or has the running one followed by another.
    pub(crate) async fn request_scan(
        self: &Arc<Self>,
        media_root: &str,
        trigger: &str,
    ) -> Result<Accepted, ClientError> {
        let queued = |task_id| {
            tracing::info!("Scan skipped/queued for {media_root}: another scan is already running");
            Ok(Accepted {
                task_id,
                queued: true,
            })
        };
        if let Some(task_id) = self.jobs.ask_again(media_root) {
            return queued(task_id);
        }
        let new = NewTask::new(KIND, format!("library:{media_root}"), trigger);
        match self.platform.tasks().start(new).await? {
            Started::Created(task) => {
                let task_id = task.id().to_owned();
                self.launch(media_root, trigger, task);
                Ok(Accepted {
                    task_id,
                    queued: false,
                })
            }
            Started::Existing(task) => {
                self.follow(media_root, &task.id);
                queued(task.id)
            }
        }
    }

    /// The result of an accepted scan once its files are stored; `None` if it failed.
    pub(crate) async fn result_of(&self, media_root: &str, task_id: &str) -> Option<Value> {
        self.jobs.left(media_root, task_id).await;
        let task = self.platform.tasks().get(task_id).await;
        let task = task.inspect_err(|error| tracing::warn!(%error, "cannot read a finished scan"));
        let task = task.ok().filter(|task| task.state == TaskState::Done)?;
        Some(task.result)
    }

    /// Takes over scans whose process went away. They start from the beginning.
    pub(crate) fn adopt_interrupted(self: &Arc<Self>) {
        let scan = Arc::clone(self);
        let tasks = self.platform.tasks();
        tasks.adopt_interrupted(KIND, move |task, before| {
            Arc::clone(&scan).resume(task, before)
        });
    }

    async fn resume(self: Arc<Self>, task: TaskHandle, before: Task) {
        let resumes = before.checkpoint["resumes"].as_u64().unwrap_or(0) + 1;
        let refused = match before.scope.strip_prefix("library:") {
            _ if resumes > MAX_RESUMES => "扫描多次中断，已停止；请重新扫描",
            None => "无法识别要扫描的媒体库",
            Some(media_root) => {
                tracing::info!("Scan resumed for {media_root} trigger={}", before.trigger);
                task.checkpoint(json!({ "resumes": resumes })).await;
                self.launch(media_root, &before.trigger, task);
                return;
            }
        };
        tracing::error!(task = %before.id, scope = %before.scope, resumes, "not resuming a scan");
        if let Err(error) = task.fail(refused).await {
            tracing::warn!(task = %before.id, %error, "could not record how a task ended");
        }
    }

    fn launch(self: &Arc<Self>, media_root: &str, trigger: &str, task: TaskHandle) {
        self.jobs.enter(media_root, task.id(), false);
        let (scan, media_root) = (Arc::clone(self), media_root.to_owned());
        let trigger = trigger.to_owned();
        tokio::spawn(async move {
            let handle = task.clone();
            task.run(|task| scan.scan(&media_root, &trigger, task))
                .await;
            let again = scan.jobs.leave(&media_root, handle.id());
            if again && !handle.is_cancelled() && scan.jobs.rest(&media_root).await {
                scan.scan_again(&media_root).await;
            }
        });
    }

    /// Waits for a scan that another generation of this module still runs.
    fn follow(self: &Arc<Self>, media_root: &str, task_id: &str) {
        self.jobs.enter(media_root, task_id, true);
        let scan = Arc::clone(self);
        let (media_root, task_id) = (media_root.to_owned(), task_id.to_owned());
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(FOLLOW_INTERVAL).await;
                match scan.platform.tasks().get(&task_id).await {
                    Ok(task) if !is_finished(task.state) => {}
                    Err(ClientError::Connect { .. } | ClientError::Timeout { .. }) => {}
                    _ => break,
                }
            }
            if scan.jobs.leave(&media_root, &task_id) {
                scan.scan_again(&media_root).await;
            }
        });
    }

    async fn scan_again(self: &Arc<Self>, media_root: &str) {
        if self.platform.handle().is_stopping() {
            return;
        }
        tracing::info!(
            "Queued changes detected during scan for {media_root}; running one follow-up scan"
        );
        if let Err(error) = self.request_scan(media_root, "queued").await {
            tracing::error!(%error, "could not start the follow-up scan for {media_root}");
        }
    }

    async fn scan(
        self: &Arc<Self>,
        media_root: &str,
        trigger: &str,
        task: TaskHandle,
    ) -> Result<Value, ScanError> {
        // The semaphore is never closed.
        let _slot = self.jobs.slots.acquire().await;
        tracing::info!("Scan started for {media_root} trigger={trigger}");
        let mut delays = RETRY_DELAYS.iter();
        let mut database = self.jobs.database.subscribe();
        let summary = loop {
            let result = tokio::select! {
                biased;
                _ = database.changed() => {
                    tracing::info!("Scan of {media_root} starts over: the database was restored");
                    continue;
                }
                result = self.scan_once(media_root, trigger, &task) => result,
            };
            let error = match result {
                Ok(summary) => break summary,
                Err(error) => error,
            };
            tracing::warn!(
                cause = error.cause(),
                "Scan of {media_root} was interrupted"
            );
            match delays.next() {
                Some(delay) if error.is_temporary() => tokio::time::sleep(*delay).await,
                _ => return Err(error),
            }
        };
        tracing::info!(
            "Scan complete for {media_root} trigger={trigger} files={}",
            summary.total
        );
        Ok(json!({
            "media_root": media_root,
            "queued": false,
            "trigger": trigger,
            "runs": 1,
            "total": summary.total,
            "removed": summary.removed,
            "cleanup_skipped": summary.cleanup_skipped,
        }))
    }

    async fn scan_once(
        &self,
        media_root: &str,
        trigger: &str,
        task: &TaskHandle,
    ) -> Result<ScanSummary, ScanError> {
        let settings = self.settings(media_root).await?;
        let library = Library {
            media_root: media_root.to_owned(),
            scraper: settings.map_or_else(|| "auto".to_owned(), |library| library.scraper),
        };
        let scope = Scope::library(media_root).map_err(|error| StorageError::Rejected {
            status: 400,
            code: "invalid_scope".to_owned(),
            message: error.to_string(),
        })?;
        let data_dir = self.platform.context().data_dir.clone().unwrap_or_default();
        let storage = self.platform.storage();
        let summary = storage
            .with_lease(&scope, LEASE_WAIT, |lease| async {
                let store = LeasedLibrary::new(lease, self.database.clone(), task.clone());
                scan_library(&store, Arc::new(DiskFs), library, data_dir, now()).await
            })
            .await?;
        self.jobs.note_outdated(media_root, summary.is_outdated);
        // Scraping starts on this event, so the lease has to be free by now.
        let completed = ScanCompletedData {
            media_root: media_root.to_owned(),
            trigger: trigger.to_owned(),
            total: i64::try_from(summary.total).unwrap_or(i64::MAX),
            removed: summary.removed,
            cleanup_skipped: summary.cleanup_skipped.clone(),
        };
        let events = self.platform.events();
        events
            .publish(
                EventType::ScanCompleted,
                format!("library:{media_root}"),
                completed,
            )
            .await
            .map_err(ScanError::Host)?;
        Ok(summary)
    }
}

pub(crate) fn is_finished(state: TaskState) -> bool {
    matches!(
        state,
        TaskState::Done | TaskState::Failed | TaskState::Cancelled
    )
}
