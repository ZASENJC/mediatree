//! 整个媒体库的刮削任务：扫描完成后启动，可以取消，中断后从检查点继续。

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures_util::{stream, FutureExt as _, StreamExt as _};
use mt_naming::py::path_name;
use mt_naming::{
    folder_season_sort_key, has_complete_scraped_data, has_local_data, ScrapedColumns,
};
use mt_store::queries::metadata::{
    episode_files, folder_representative, scrape_targets, FolderReach,
};
use mt_store::Row;
use sdk::{ClientError, NewTask, Started, StorageError, TaskHandle};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::artwork::publish_applied;
use crate::episodes::{season_of, Season, Source};
use crate::gate::bounded;
use crate::module::Metadata;
use crate::plugin::PluginError;
use crate::resolve::{Found, Options, Subject};
use crate::scrapers::{Scrapers, NONE};
use crate::write::FolderWrite;

pub const KIND: &str = "scrape";
/// 一次提交的目录数。中断时最多重做这么多。
const COMMIT_FOLDERS: usize = 16;
/// storaged 重启或租约被接管之后，隔多久再提交一次。
const COMMIT_RETRIES: [u64; 5] = [1, 2, 5, 15, 30];
/// 大媒体库的扫描会长时间占着租约，每次等一分钟，总共等这么多次。
const LEASE_ATTEMPTS: u32 = 15;

/// 任务的参数。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub media_root: String,
    pub trigger: String,
}

impl Request {
    /// 只有用户手动触发的扫描不读刮削缓存。
    fn bypass_cache(&self) -> bool {
        self.trigger == "manual"
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(default)]
struct Counts {
    success: u64,
    failed: u64,
    skipped: u64,
    scrape_errors: u64,
}

/// 续跑位置。目录按代表影片的 id 顺序提交，所以记住最后一个 id 就够了。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Checkpoint {
    after: i64,
    counts: Counts,
    reasons: BTreeMap<String, u64>,
    /// 正要提交的目录。中断后用它判断哪些已经写进去了。
    writing: Vec<Planned>,
    /// 等其他季都匹配完再处理的目录。
    merges: Vec<Merge>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Planned {
    folder: String,
    source: String,
    source_id: String,
    merge: Option<(i64, i64)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Merge {
    folder: String,
    series: i64,
    season: i64,
}

enum Outcome {
    Skipped,
    /// 上次中断前已经写入，已计过数。
    Recovered,
    Failed,
    Fatal(String),
    Write(Box<FolderWrite>, Option<Season>),
}

/// 一个任务里不变的部分。
struct Job<'a> {
    request: &'a Request,
    scrapers: Scrapers,
    chain: Vec<String>,
    recovered: BTreeSet<String>,
    board: Board,
}

/// 进度。丢弃时把并发数归零，取消和中断都会走到这里。
struct Board {
    task: TaskHandle,
    limits: (usize, usize),
    state: Mutex<BoardState>,
}

#[derive(Default)]
struct BoardState {
    total: u64,
    active: u64,
    counts: Counts,
    reasons: BTreeMap<String, u64>,
}

impl Board {
    fn state(&self) -> MutexGuard<'_, BoardState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn update(&self, change: impl FnOnce(&mut BoardState)) {
        let mut state = self.state();
        change(&mut state);
        let counts = state.counts;
        self.task.progress(json!({
            "done": counts.success + counts.failed + counts.skipped,
            "total": state.total,
            "success": counts.success,
            "failed": counts.failed,
            "skipped": counts.skipped,
            "active_concurrency": state.active,
            "per_library_concurrency": self.limits.0,
            "global_concurrency": self.limits.1,
            "scrape_errors": counts.scrape_errors,
        }));
    }

    fn report(&self, errors: &[PluginError]) {
        if !errors.is_empty() {
            self.update(|state| {
                state.counts.scrape_errors += errors.len() as u64;
                for error in errors {
                    *state.reasons.entry(error.to_string()).or_default() += 1;
                }
            });
        }
    }

    fn enter(&self) -> Active<'_> {
        self.update(|state| state.active += 1);
        Active(self)
    }
}

impl Drop for Board {
    fn drop(&mut self) {
        self.update(|state| state.active = 0);
    }
}

struct Active<'a>(&'a Board);

impl Drop for Active<'_> {
    fn drop(&mut self) {
        self.0
            .update(|state| state.active = state.active.saturating_sub(1));
    }
}

impl Metadata {
    /// 为媒体库启动刮削。已有任务在跑时，等它结束再开始。
    pub async fn start_library(self: Arc<Self>, request: Request) -> Result<(), ClientError> {
        let library = request.media_root.clone();
        self.queued().insert(library.clone(), request);
        self.start_queued(library).await
    }

    async fn start_queued(self: Arc<Self>, library: String) -> Result<(), ClientError> {
        let Some(request) = self.queued().get(&library).cloned() else {
            return Ok(());
        };
        let payload = serde_json::to_value(&request).unwrap_or_default();
        let scope = format!("library:{library}");
        let new = NewTask::new(KIND, scope, &request.trigger).payload(payload);
        if let Started::Created(task) = self.platform.tasks().start(new).await? {
            // 任务从头读数据库，创建期间排上的扫描也包含在内。
            self.queued().remove(&library);
            tokio::spawn(self.run_library(task, request, Value::Null));
        }
        Ok(())
    }

    /// 执行一个任务，结束后接着处理期间排队的扫描。
    pub fn run_library(
        self: Arc<Self>,
        task: TaskHandle,
        request: Request,
        checkpoint: Value,
    ) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(async move {
            let checkpoint = serde_json::from_value(checkpoint).unwrap_or_default();
            let this = &*self;
            let request = &request;
            let work = |task: TaskHandle| async move {
                let work = this.scrape_library(task.clone(), request, checkpoint);
                match this.until_restored(work).await {
                    Some(result) => result,
                    None => {
                        task.cancelled().await;
                        Err(String::new())
                    }
                }
            };
            task.run(work).await;
            let library = request.media_root.clone();
            if let Err(error) = Arc::clone(&self).start_queued(library.clone()).await {
                tracing::warn!(library, %error, "排队的刮削没有启动");
            }
        })
    }

    async fn scrape_library(
        &self,
        task: TaskHandle,
        request: &Request,
        mut checkpoint: Checkpoint,
    ) -> Result<Value, String> {
        let library = request.media_root.as_str();
        let (scrapers, settings) = self.library(library).await.map_err(internal)?;
        if !settings.enabled || settings.scraper == NONE {
            return Ok(json!({ "total": 0, "scraper": settings.scraper }));
        }
        let config = self.platform.config().snapshot();
        let parallel = bounded(config.get("scrape_concurrency_per_library"), 4);
        let global = bounded(config.get("scrape_global_concurrency"), 8);
        let root = library.to_owned();
        let read = self
            .database
            .read(move |store| scrape_targets(store.connection(), &root));
        let mut targets = read.await.map_err(internal)?;
        targets.retain(|row| row.id() > Some(checkpoint.after));
        // 必须在读目录之后：被中断的提交可能刚刚才落库，反过来读会漏掉它的通知。
        let recovered = self.recover(library, &mut checkpoint).await?;
        let job = &Job {
            request,
            chain: scrapers.chain(Some(&settings.scraper)),
            scrapers,
            recovered,
            board: Board {
                task,
                limits: (parallel, global),
                state: Mutex::default(),
            },
        };
        tracing::info!(library, scraper = settings.scraper, chain = ?job.chain, "开始刮削");
        let remaining = targets.len() - targets.iter().filter(|row| job.is_recovered(row)).count();
        job.board.update(|state| {
            let counts = checkpoint.counts;
            state.total = counts.success + counts.failed + counts.skipped + remaining as u64;
            state.counts = counts;
            state.reasons.clone_from(&checkpoint.reasons);
        });

        let (sender, mut receiver) = mpsc::channel(COMMIT_FOLDERS);
        let scraping = async move {
            let outcomes = stream::iter(targets).map(|row| self.scrape_target(job, row).boxed());
            let mut outcomes = std::pin::pin!(outcomes.buffered(parallel));
            while let Some(outcome) = outcomes.next().await {
                let _ = sender.send(outcome).await;
            }
        };
        let committing = async {
            let mut chunk = Vec::new();
            while receiver.recv_many(&mut chunk, COMMIT_FOLDERS).await > 0 {
                let outcomes = std::mem::take(&mut chunk);
                self.commit(job, &mut checkpoint, outcomes).await?;
            }
            Ok::<_, String>(())
        };
        // 等租约提交时，刮削继续进行。提交失败则不再等还没回来的请求。
        tokio::select! {
            result = committing => result?,
            () = async { scraping.await; std::future::pending().await } => {}
        }
        self.finish_merges(job, &mut checkpoint).await;
        Ok(job.result())
    }

    /// 上次中断时正在提交的目录：已经写进去的不再刮，也不再写。
    async fn recover(
        &self,
        library: &str,
        checkpoint: &mut Checkpoint,
    ) -> Result<BTreeSet<String>, String> {
        let mut recovered = BTreeSet::new();
        for planned in std::mem::take(&mut checkpoint.writing) {
            let (root, folder) = (library.to_owned(), planned.folder.clone());
            let read = self.database.read(move |store| {
                let connection = store.connection();
                let row = folder_representative(connection, &root, &folder, FolderReach::Exact)?;
                let files = episode_files(connection, &root, &folder)?;
                Ok((row, files))
            });
            let (row, files) = read.await.map_err(internal)?;
            let Some(row) = row.filter(|row| planned.is_stored(row)) else {
                continue;
            };
            let movie_ids: Vec<i64> = files.iter().map(|file| file.id).collect();
            let cover = row.text("cover_remote").unwrap_or("");
            publish_applied(&self.platform, library, &movie_ids, cover, false).await;
            checkpoint.counts.success += 1;
            checkpoint.merges.extend(planned.merge());
            recovered.insert(planned.folder);
        }
        Ok(recovered)
    }

    async fn scrape_target(&self, job: &Job<'_>, row: Row) -> (i64, Outcome) {
        (
            row.id().unwrap_or_default(),
            self.scrape_folder(job, &row).await,
        )
    }

    async fn scrape_folder(&self, job: &Job<'_>, row: &Row) -> Outcome {
        let folder = row.text("folder_levels").unwrap_or("");
        if job.is_recovered(row) {
            return Outcome::Recovered;
        }
        if path_name(folder).is_empty() || is_settled(row).await {
            return Outcome::Skipped;
        }
        let subject = Subject::of_movie(row).await;
        let _permit = self.global.enter(job.board.limits.1).await;
        let _active = job.board.enter();
        let options = Options {
            library: &job.request.media_root,
            bypass_cache: job.request.bypass_cache(),
            check_title: true,
        };
        let attempt = self
            .run_chain(&job.scrapers, &job.chain, &subject, options)
            .await;
        job.board.report(&attempt.errors);
        let Some(found) = attempt.found else {
            tracing::info!(folder, failures = attempt.failures.join("; "), "没有刮削到");
            return match attempt.errors.first() {
                Some(error) if attempt.fatal => Outcome::Fatal(error.to_string()),
                _ => Outcome::Failed,
            };
        };
        self.prepare(job, row, folder, subject, found).await
    }

    /// 补上分集资料，得到要写的内容。
    async fn prepare(
        &self,
        job: &Job<'_>,
        row: &Row,
        folder: &str,
        subject: Subject,
        found: Found,
    ) -> Outcome {
        let library = &job.request.media_root;
        let source = Source {
            library,
            bypass_cache: job.request.bypass_cache(),
        };
        let mut write = FolderWrite {
            folder: folder.to_owned(),
            javdb_cache: found.scraped.javdb_cache(&subject.code),
            review: found.review,
            ..FolderWrite::default()
        };
        let mut merge = None;
        let stored = (row.integer("tmdb_season"), row.integer("tmdb_episode"));
        let season = season_of(&found.scraped, folder, stored.0);
        let mut fields = found.scraped.fields.clone();
        if let (Some(series), (Some(number), Some(episode))) = (found.scraped.series(), stored) {
            let season = Season { series, number };
            if let Some(credits) = self.episode_credits(source, season, episode).await {
                let people = |text: &str| serde_json::from_str(text).unwrap_or_else(|_| json!([]));
                fields.insert("cast".to_owned(), people(&credits.cast));
                fields.insert("crew".to_owned(), people(&credits.crew));
            }
        }
        if let Some(season) = season {
            let files = self.files(library, folder).await;
            match self.match_season(source, season, &files).await {
                Ok(matched) => {
                    write.episodes = matched.episodes;
                    merge = matched.merge.then_some(season);
                }
                Err(error) => job.board.report(&[error]),
            }
        }
        tracing::info!(
            folder,
            step = found.step,
            source_id = found.scraped.source_id(),
            title = found.scraped.title(),
            pending_review = write.review.is_some(),
            "刮削到结果"
        );
        write.fields = fields;
        Outcome::Write(Box::new(write), merge)
    }

    async fn commit(
        &self,
        job: &Job<'_>,
        checkpoint: &mut Checkpoint,
        outcomes: Vec<(i64, Outcome)>,
    ) -> Result<(), String> {
        let last = outcomes.last().map(|(id, _)| *id);
        let (mut skipped, mut failed, mut fatal) = (0, 0, None);
        let mut writes = Vec::new();
        for (_, outcome) in outcomes {
            match outcome {
                Outcome::Skipped => skipped += 1,
                Outcome::Recovered => {}
                Outcome::Failed => failed += 1,
                // 之后的目录留给下一次，续跑位置不再前进。
                Outcome::Fatal(reason) => {
                    fatal = Some(reason);
                    break;
                }
                Outcome::Write(write, merge) => {
                    checkpoint.writing.push(Planned::new(&write, merge));
                    writes.push(*write);
                }
            }
        }
        if !writes.is_empty() {
            job.board.task.checkpoint(job.saved(checkpoint)).await;
        }
        let library = &job.request.media_root;
        let results = self.write_with_retries(library, &writes).await?;
        let planned = std::mem::take(&mut checkpoint.writing);
        let mut success = 0;
        for (planned, result) in planned.into_iter().zip(results) {
            match result {
                Ok(_) => {
                    success += 1;
                    checkpoint.merges.extend(planned.merge());
                }
                Err(reason) => {
                    failed += 1;
                    let mut state = job.board.state();
                    *state.reasons.entry(reason).or_default() += 1;
                }
            }
        }
        job.board.update(|state| {
            state.counts.success += success;
            state.counts.failed += failed;
            state.counts.skipped += skipped;
        });
        if let Some(reason) = fatal {
            return Err(reason);
        }
        checkpoint.after = last.unwrap_or(checkpoint.after);
        job.board.task.checkpoint(job.saved(checkpoint)).await;
        Ok(())
    }

    /// 命令可以重复执行，所以连不上或丢了租约时直接重来。
    async fn write_with_retries(
        &self,
        library: &str,
        writes: &[FolderWrite],
    ) -> Result<Vec<crate::write::FolderResult>, String> {
        let mut delays = COMMIT_RETRIES.into_iter();
        let mut waited = 0;
        loop {
            let error = match self.write_folders(library, writes).await {
                Ok(results) => return Ok(results),
                Err(StorageError::LeaseBusy { .. }) => {
                    waited += 1;
                    if waited < LEASE_ATTEMPTS {
                        continue;
                    }
                    return Err("媒体库一直被其他任务占用，刮削没有完成".to_owned());
                }
                Err(error) => error,
            };
            tracing::warn!(library, %error, "刮削结果没有提交成功");
            match delays.next() {
                Some(delay) => tokio::time::sleep(Duration::from_secs(delay)).await,
                None => return Err("数据库服务不可用，刮削没有完成".to_owned()),
            }
        }
    }

    /// 前面的季都匹配完之后，才算得出并季的偏移。
    async fn finish_merges(&self, job: &Job<'_>, checkpoint: &mut Checkpoint) {
        let library = job.request.media_root.as_str();
        checkpoint
            .merges
            .sort_by_key(|merge| folder_season_sort_key(path_name(&merge.folder)));
        while let Some(merge) = checkpoint.merges.first().cloned() {
            let season = Season {
                series: merge.series,
                number: merge.season,
            };
            let source = Source {
                library,
                bypass_cache: job.request.bypass_cache(),
            };
            if let Err(error) = self.merge_season(source, &merge.folder, season).await {
                tracing::warn!(library, folder = merge.folder, error, "并季匹配失败");
            }
            checkpoint.merges.remove(0);
            job.board.task.checkpoint(job.saved(checkpoint)).await;
        }
    }
}

impl Job<'_> {
    fn is_recovered(&self, row: &Row) -> bool {
        row.text("folder_levels")
            .is_some_and(|folder| self.recovered.contains(folder))
    }

    fn saved(&self, checkpoint: &Checkpoint) -> Value {
        let state = self.board.state();
        let saved = Checkpoint {
            counts: state.counts,
            reasons: state.reasons.clone(),
            ..checkpoint.clone()
        };
        serde_json::to_value(saved).unwrap_or_default()
    }

    /// 任务的结果，`errors` 是出过的故障和次数。
    fn result(&self) -> Value {
        let state = self.board.state();
        let errors: Vec<_> = state
            .reasons
            .iter()
            .map(|(message, count)| json!({ "message": message, "count": count }))
            .collect();
        json!({
            "total": state.total,
            "success": state.counts.success,
            "failed": state.counts.failed,
            "skipped": state.counts.skipped,
            "scrape_errors": state.counts.scrape_errors,
            "errors": errors,
        })
    }
}

impl Planned {
    fn new(write: &FolderWrite, merge: Option<Season>) -> Self {
        let text = |key: &str| write.fields.get(key).and_then(Value::as_str).unwrap_or("");
        Self {
            folder: write.folder.clone(),
            source: text("scraper_source").to_owned(),
            source_id: text("source_id").to_owned(),
            merge: merge.map(|season| (season.series, season.number)),
        }
    }

    fn is_stored(&self, row: &Row) -> bool {
        let stored = |name: &str| row.text(name).unwrap_or("");
        !self.source_id.is_empty()
            && stored("scraper_source") == self.source
            && stored("source_id") == self.source_id
    }

    fn merge(&self) -> Option<Merge> {
        self.merge.map(|(series, season)| Merge {
            folder: self.folder.clone(),
            series,
            season,
        })
    }
}

/// 本地资料齐全，或者已经刮削完整。
async fn is_settled(row: &Row) -> bool {
    let columns = ScrapedColumns {
        title: row.text("title"),
        cover_local: row.text("cover_local"),
        cover_remote: row.text("cover_remote"),
        tmdb_id: row.integer("tmdb_id"),
        source_id: row.text("source_id"),
        bangumi_id: row.text("bangumi_id"),
        javdb_id: row.text("javdb_id"),
        javdb_url: row.text("javdb_url"),
    };
    if has_complete_scraped_data(&columns) {
        return true;
    }
    let owned = |name: &str| row.text(name).map(str::to_owned);
    let (local, cover) = (owned("local_metadata"), owned("cover_local"));
    sdk::web::blocking(move || {
        // 短的是缓存键，长的是媒体目录里的文件。
        let exists =
            |cover: &str| cover.chars().count() <= 64 || std::path::Path::new(cover).exists();
        has_local_data(local.as_deref(), cover.as_deref(), exists)
    })
    .await
}

/// 任务失败时给用户看的话，细节进日志。
fn internal(error: impl Display) -> String {
    tracing::error!(%error, "刮削任务读不到数据库");
    "读取数据库失败，刮削没有完成".to_owned()
}
