//! 整个媒体库的刮削任务：扫描完成后启动，可以取消，中断后从检查点继续。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Display;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures_util::{stream, FutureExt as _, StreamExt as _};
use mt_naming::folder_season_sort_key;
use mt_naming::py::path_name;
use mt_store::queries::metadata::{
    episode_files, folder_representative, stored_movie, FolderReach,
};
use mt_store::queries::scan::known_files;
use mt_store::queries::QueryError;
use mt_store::{ReadOnlyStore, Row};
use sdk::{ClientError, NewTask, Started, StorageError, TaskHandle};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use storage_api::args::EpisodeEntry;
use tokio::sync::mpsc;

use crate::artwork::publish_applied;
use crate::episodes::{season_of, Season, Source};
use crate::gate::bounded;
use crate::module::Metadata;
use crate::outage::Outages;
use crate::plugin::{display_name, plugin_of, PluginError, Reason, TMDB};
use crate::resolve::{parent_of, Attempt, Found, Options, Subject};
use crate::scrapers::{Scrapers, NONE};
use crate::write::FolderWrite;

pub const KIND: &str = "scrape";
/// 一次提交的目录数。中断时最多重做这么多。
const COMMIT_FOLDERS: usize = 16;
/// storaged 重启或租约被接管之后，隔多久再提交一次。
const COMMIT_RETRIES: [u64; 5] = [1, 2, 5, 15, 30];
/// 大媒体库的扫描会长时间占着租约，每次等一分钟，总共等这么多次。
const LEASE_ATTEMPTS: u32 = 15;
/// 任务总结里最多列出这么多种带插件说明的原因。
const MAX_REASONS: usize = 20;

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
    /// 还没写的目录，要等前面的季都写完才算得出并季的偏移。续跑时重新刮削。
    waiting: BTreeSet<String>,
    /// 因为出错没有写的目录。它后面的季算不准偏移，也留给下一次。
    broken: BTreeSet<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Planned {
    folder: String,
    /// 只写这几部影片。空的时候是整个目录。
    #[serde(default)]
    movies: Vec<i64>,
    source: String,
    source_id: String,
}

pub(crate) enum Outcome {
    Skipped,
    /// 上次中断前已经写入，已计过数。
    Recovered,
    NotFound,
    /// 出过错。什么都不写，下次刮削才会重试。
    Broken,
    Fatal(String),
    Write(Box<FolderWrite>),
    /// TMDB 没有这一季，等前面的季写完再写。
    Merge(Box<FolderWrite>, Season),
}

struct Scraped {
    id: i64,
    folder: String,
    outcome: Outcome,
}

/// 一个任务里不变的部分。
pub(crate) struct Job<'a> {
    request: &'a Request,
    pub scrapers: Scrapers,
    chain: Vec<String>,
    recovered: BTreeSet<String>,
    outages: Outages,
    pub board: Board,
}

/// 进度。丢弃时把并发数归零，取消和中断都会走到这里。
pub(crate) struct Board {
    task: TaskHandle,
    pub limits: (usize, usize),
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
                    let mut reason = error.to_string();
                    let is_new = !state.reasons.contains_key(&reason);
                    // 插件的说明可能部部不同，种类多了就只留原因。
                    if is_new && state.reasons.len() >= MAX_REASONS {
                        reason = error.summary();
                    }
                    *state.reasons.entry(reason).or_default() += 1;
                }
            });
        }
    }

    pub fn enter(&self) -> Active<'_> {
        self.update(|state| state.active += 1);
        Active(self)
    }
}

impl Drop for Board {
    fn drop(&mut self) {
        self.update(|state| state.active = 0);
    }
}

pub(crate) struct Active<'a>(&'a Board);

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
            .read(move |store| Ok(by_folder(main_movies(store, &root)?)));
        let mut targets = read.await.map_err(internal)?;
        targets.retain(|rows| {
            let folder = rows[0].text("folder_levels").unwrap_or("");
            rows[0].id() > Some(checkpoint.after) || checkpoint.waiting.contains(folder)
        });
        // 必须在读目录之后：被中断的提交可能刚刚才落库，反过来读会漏掉它的通知。
        let recovered = self.recover(library, &mut checkpoint).await?;
        let job = &Job {
            request,
            chain: scrapers.chain(Some(&settings.scraper)),
            scrapers,
            recovered,
            outages: Outages::new(self.outage_pause),
            board: Board {
                task,
                limits: (parallel, global),
                state: Mutex::default(),
            },
        };
        tracing::info!(library, scraper = settings.scraper, chain = ?job.chain, "开始刮削");
        let remaining = targets.len()
            - targets
                .iter()
                .filter(|rows| job.is_recovered(&rows[0]))
                .count();
        job.board.update(|state| {
            let counts = checkpoint.counts;
            state.total = counts.success + counts.failed + counts.skipped + remaining as u64;
            state.counts = counts;
            state.reasons.clone_from(&checkpoint.reasons);
        });

        let (sender, mut receiver) = mpsc::channel(COMMIT_FOLDERS);
        let scraping = async move {
            let outcomes = stream::iter(targets).map(|rows| self.scrape_target(job, rows).boxed());
            let mut outcomes = std::pin::pin!(outcomes.buffered(parallel));
            while let Some(outcome) = outcomes.next().await {
                let _ = sender.send(outcome).await;
            }
        };
        let mut merges = Vec::new();
        let committing = async {
            let mut chunk = Vec::new();
            while receiver.recv_many(&mut chunk, COMMIT_FOLDERS).await > 0 {
                let scraped = std::mem::take(&mut chunk);
                merges.extend(self.commit(job, &mut checkpoint, scraped).await?);
            }
            Ok::<_, String>(())
        };
        // 等租约提交时，刮削继续进行。提交失败则不再等还没回来的请求。
        tokio::select! {
            result = committing => result?,
            () = async { scraping.await; std::future::pending().await } => {}
        }
        self.commit_merges(job, &mut checkpoint, merges).await?;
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
            let (root, sought) = (library.to_owned(), planned.clone());
            let read = self
                .database
                .read(move |store| sought.written(store, &root));
            let written = read.await.map_err(internal)?;
            if written.is_empty() || !written.iter().all(|(row, _)| planned.is_stored(row)) {
                continue;
            }
            for (row, movie_ids) in written {
                let cover = row.text("cover_remote").unwrap_or("");
                publish_applied(&self.platform, library, &movie_ids, cover, false).await;
            }
            checkpoint.counts.success += 1;
            recovered.insert(planned.folder);
        }
        Ok(recovered)
    }

    async fn scrape_target(&self, job: &Job<'_>, rows: Vec<Row>) -> Scraped {
        Scraped {
            id: rows[0].id().unwrap_or_default(),
            folder: rows[0].text("folder_levels").unwrap_or("").to_owned(),
            outcome: self.scrape_folder(job, &rows).await,
        }
    }

    /// 处理一个目录。`rows` 是直接在里面的正片，第一部代表整个目录。
    async fn scrape_folder(&self, job: &Job<'_>, rows: &[Row]) -> Outcome {
        let row = &rows[0];
        let folder = row.text("folder_levels").unwrap_or("");
        if job.is_recovered(row) {
            return Outcome::Recovered;
        }
        if path_name(folder).is_empty() {
            return Outcome::Skipped;
        }
        if let Some(outcome) = self.fill(job, folder, rows).await {
            return outcome;
        }
        let library = job.library();
        if self.is_settled(library, row).await {
            return Outcome::Skipped;
        }
        let subject = Subject::of_movie(row).await;
        let _permit = self.global.enter(job.board.limits.1).await;
        let _active = job.board.enter();
        let options = Options {
            library,
            bypass_cache: job.request.bypass_cache(),
            check_title: true,
            outages: Some(&job.outages),
        };
        let attempt = self
            .run_chain(&job.scrapers, &job.chain, &subject, options)
            .await;
        job.board.report(&attempt.errors);
        job.report_paused(&attempt);
        let Some(found) = attempt.found else {
            tracing::info!(folder, failures = attempt.failures.join("; "), "没有刮削到");
            return match attempt.errors.first() {
                Some(error) if attempt.fatal => Outcome::Fatal(error.to_string()),
                None if attempt.paused.is_empty() => Outcome::NotFound,
                _ => Outcome::Broken,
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
        let source = job.source();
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
                Ok(Some(episodes)) => write.episodes = episodes,
                Ok(None) => merge = Some(season),
                Err(error) => return job.failed(folder, &error),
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
        let write = Box::new(write);
        match merge {
            Some(season) => Outcome::Merge(write, season),
            None => Outcome::Write(write),
        }
    }

    /// 写入一批结果，返回要等到最后才能写的季。
    async fn commit(
        &self,
        job: &Job<'_>,
        checkpoint: &mut Checkpoint,
        scraped: Vec<Scraped>,
    ) -> Result<Vec<(FolderWrite, Season)>, String> {
        let last = scraped.last().map_or(0, |scraped| scraped.id);
        let (mut skipped, mut failed, mut fatal) = (0, 0, None);
        let (mut writes, mut merges) = (Vec::new(), Vec::new());
        let mut broken = Vec::new();
        for Scraped {
            folder, outcome, ..
        } in scraped
        {
            // 续跑时重新刮削的目录，这里才有了结果。
            checkpoint.waiting.remove(&folder);
            match outcome {
                Outcome::Skipped => skipped += 1,
                Outcome::Recovered => {}
                Outcome::NotFound => failed += 1,
                Outcome::Broken => {
                    failed += 1;
                    broken.push(folder);
                }
                // 之后的目录留给下一次，续跑位置不再前进。
                Outcome::Fatal(reason) => {
                    fatal = Some(reason);
                    break;
                }
                Outcome::Write(write) => writes.push(*write),
                Outcome::Merge(write, season) => {
                    checkpoint.waiting.insert(folder);
                    merges.push((*write, season));
                }
            }
        }
        self.write_planned(job, checkpoint, &writes).await?;
        checkpoint.broken.extend(broken);
        job.board.update(|state| {
            state.counts.failed += failed;
            state.counts.skipped += skipped;
        });
        if let Some(reason) = fatal {
            return Err(reason);
        }
        checkpoint.after = checkpoint.after.max(last);
        job.board.task.checkpoint(job.saved(checkpoint)).await;
        Ok(merges)
    }

    /// 前面的季都写完之后，才算得出并季的偏移。
    async fn commit_merges(
        &self,
        job: &Job<'_>,
        checkpoint: &mut Checkpoint,
        mut merges: Vec<(FolderWrite, Season)>,
    ) -> Result<(), String> {
        merges.sort_by_key(|(_, season)| season.number);
        for (mut write, season) in merges {
            let folder = write.folder.clone();
            if checkpoint.is_after_broken(&folder, season) {
                tracing::warn!(folder, "前面的季没有刮削成功，这个目录留给下一次");
                checkpoint.broken.insert(folder.clone());
                job.board.update(|state| state.counts.failed += 1);
            } else {
                match self.merged_episodes(job, &write, season).await? {
                    Ok(episodes) => {
                        write.episodes = episodes;
                        self.write_planned(job, checkpoint, &[write]).await?;
                    }
                    Err(error) => {
                        tracing::warn!(folder, %error, "没有取到分集资料，这个目录留给下一次");
                        job.board.report(&[error]);
                        checkpoint.broken.insert(folder.clone());
                        job.board.update(|state| state.counts.failed += 1);
                    }
                }
            }
            checkpoint.waiting.remove(&folder);
            job.board.task.checkpoint(job.saved(checkpoint)).await;
        }
        Ok(())
    }

    async fn merged_episodes(
        &self,
        job: &Job<'_>,
        write: &FolderWrite,
        season: Season,
    ) -> Result<Result<Vec<EpisodeEntry>, PluginError>, String> {
        let (library, folder) = (job.library(), &write.folder);
        let target = self.merge_target(library, folder, season).await;
        let Some(merge) = target.map_err(internal)? else {
            return Ok(Ok(Vec::new()));
        };
        let mut files = self.files(library, folder).await;
        files.retain(|file| write.movies.is_empty() || write.movies.contains_key(&file.id));
        let matched = self.match_merged(job.source(), merge, &files);
        Ok(job.ask(TMDB, matched).await)
    }

    /// 先记下要写的目录再写，中断后才认得出哪些已经写进去了。
    async fn write_planned(
        &self,
        job: &Job<'_>,
        checkpoint: &mut Checkpoint,
        writes: &[FolderWrite],
    ) -> Result<(), String> {
        if writes.is_empty() {
            return Ok(());
        }
        checkpoint.writing = writes.iter().map(Planned::new).collect();
        job.board.task.checkpoint(job.saved(checkpoint)).await;
        let library = &job.request.media_root;
        let results = self.write_with_retries(library, writes).await?;
        let planned = std::mem::take(&mut checkpoint.writing);
        job.board.update(|state| {
            for (planned, result) in planned.into_iter().zip(results) {
                if let Err(reason) = result {
                    state.counts.failed += 1;
                    *state.reasons.entry(reason).or_default() += 1;
                    checkpoint.broken.insert(planned.folder);
                } else {
                    state.counts.success += 1;
                }
            }
        });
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
}

impl Checkpoint {
    /// 前面有哪一季这次没有写成。
    fn is_after_broken(&self, folder: &str, season: Season) -> bool {
        let parent = parent_of(folder);
        let number = |folder: &str| folder_season_sort_key(path_name(folder));
        let earlier = |other: &String| parent_of(other) == parent && number(other) < season.number;
        !parent.is_empty() && self.broken.iter().any(earlier)
    }
}

impl Job<'_> {
    pub fn library(&self) -> &str {
        &self.request.media_root
    }

    /// 请求一个来源。它连不上而暂停时不请求，直接返回错误。
    pub async fn ask<T>(
        &self,
        plugin: &str,
        call: impl Future<Output = Result<T, PluginError>>,
    ) -> Result<T, PluginError> {
        if !self.outages.allows(plugin) {
            return Err(PluginError {
                plugin: plugin.to_owned(),
                reason: Reason::Paused,
                message: String::new(),
            });
        }
        let answer = call.await;
        let unreachable = |error: &PluginError| error.reason.is_unreachable();
        self.outages
            .record(plugin, !answer.as_ref().is_err_and(unreachable));
        answer
    }

    /// 按编号取资料时出错。
    pub fn failed(&self, folder: &str, error: &PluginError) -> Outcome {
        tracing::warn!(folder, %error, "没有取到资料，这个目录留给下一次");
        self.board.report(std::slice::from_ref(error));
        if error.reason.is_fatal() {
            Outcome::Fatal(error.to_string())
        } else {
            Outcome::Broken
        }
    }

    pub fn source(&self) -> Source<'_> {
        Source {
            library: &self.request.media_root,
            bypass_cache: self.request.bypass_cache(),
        }
    }

    /// 总结里写明哪个来源连不上，次数是跳过它的影片数。
    fn report_paused(&self, attempt: &Attempt) {
        for plugin in &attempt.paused {
            let mut steps = self.chain.iter().filter(|step| plugin_of(step) == plugin);
            let instead = if attempt.held {
                "指定了编号的影片留给下一次"
            } else if steps.any(|step| self.scrapers.falls_back(step)) {
                "已改用 Bangumi"
            } else {
                "已暂停使用"
            };
            let message = format!("{} 无法连接，{instead}", display_name(plugin));
            *self.board.state().reasons.entry(message).or_default() += 1;
        }
    }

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
    fn new(write: &FolderWrite) -> Self {
        let text = |key: &str| write.fields.get(key).and_then(Value::as_str).unwrap_or("");
        Self {
            folder: write.folder.clone(),
            movies: write.movies.keys().copied().collect(),
            source: text("scraper_source").to_owned(),
            source_id: text("source_id").to_owned(),
        }
    }

    /// 它要写的影片现在的样子，以及各自代表哪些影片。
    fn written(
        &self,
        store: &ReadOnlyStore,
        library: &str,
    ) -> Result<Vec<(Row, Vec<i64>)>, QueryError> {
        let connection = store.connection();
        if self.movies.is_empty() {
            let row = folder_representative(connection, library, &self.folder, FolderReach::Exact)?;
            let files = episode_files(connection, library, &self.folder)?;
            let ids = files.iter().map(|file| file.id).collect();
            return Ok(row.map(|row| (row, ids)).into_iter().collect());
        }
        let row = |id: &i64| Ok(stored_movie(connection, *id)?.map(|row| (row, vec![*id])));
        self.movies
            .iter()
            .map(row)
            .filter_map(Result::transpose)
            .collect()
    }

    fn is_stored(&self, row: &Row) -> bool {
        let stored = |name: &str| row.text(name).unwrap_or("");
        !self.source_id.is_empty()
            && stored("scraper_source") == self.source
            && stored("source_id") == self.source_id
    }
}

/// 媒体库的全部正片，按 id 排序。
fn main_movies(store: &ReadOnlyStore, library: &str) -> Result<Vec<Row>, QueryError> {
    let mut movies = Vec::new();
    for file in known_files(store.connection(), library)? {
        let Some(mut row) = stored_movie(store.connection(), file.id)? else {
            continue;
        };
        let is_special = row.text("content_role") == Some("special");
        if !is_special && !row.text("folder_levels").unwrap_or("").is_empty() {
            for large in ["scraper_raw", "overview", "cast", "crew"] {
                row.take(large);
            }
            movies.push(row);
        }
    }
    Ok(movies)
}

/// 按目录分组，目录按第一部影片的 id 排序。
fn by_folder(movies: Vec<Row>) -> Vec<Vec<Row>> {
    let mut positions = HashMap::new();
    let mut folders: Vec<Vec<Row>> = Vec::new();
    for row in movies {
        let folder = row.text("folder_levels").unwrap_or("").to_owned();
        let position = *positions.entry(folder).or_insert(folders.len());
        if position == folders.len() {
            folders.push(Vec::new());
        }
        folders[position].push(row);
    }
    folders
}

/// 任务失败时给用户看的话，细节进日志。
pub(crate) fn internal(error: impl Display) -> String {
    tracing::error!(%error, "刮削任务读不到数据库");
    "读取数据库失败，刮削没有完成".to_owned()
}
