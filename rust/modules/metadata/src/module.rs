use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::extract::{DefaultBodyLimit, State};
use axum::response::Response;
use contracts::events::{EventEnvelope, EventType, LibrarySettingsChangedData, ScanCompletedData};
use mt_store::queries::QueryError;
use mt_store::ReadOnlyStore;
use sdk::web::{self, Failure, JsonObject};
use sdk::{Database, DatabaseError, Module, ModuleManifest, ModuleRoutes, Platform, Routes};
use serde_json::json;
use storage_api::args::{ClearReason, ClearScraped};
use storage_api::CommandName;
use tokio::sync::watch;

use crate::gate::Gate;
use crate::library::{Request, KIND};
use crate::outage::PAUSE;
use crate::plugin::Plugins;
use crate::plugin_host::PluginHost;
use crate::recheck::Schedule;
use crate::scrapers::{Library, Scrapers, NONE};
use crate::write::library_scope;
use crate::{manual, manual_folder, passthrough, plugins_admin, search};

/// 等进行中的刮削停下来的时间。
const STOP_WAIT: Duration = Duration::from_secs(20);
const CLEAR_WAIT: Duration = Duration::from_secs(60);

pub struct Metadata {
    pub(crate) platform: Platform,
    pub(crate) database: Database,
    pub(crate) plugins: Plugins,
    pub(crate) plugin_host: PluginHost,
    /// 改动插件的操作一次只做一个。
    pub(crate) plugin_changes: tokio::sync::Mutex<()>,
    /// 所有媒体库合计同时刮削的目录数。
    pub(crate) global: Gate,
    manifest: ModuleManifest,
    /// 等当前任务结束后再刮削的媒体库。
    queued: Mutex<BTreeMap<String, Request>>,
    /// 数据库从备份恢复过几次。
    restores: watch::Sender<u64>,
    /// 连不上的来源暂停多久。
    pub(crate) outage_pause: Duration,
    pub(crate) recheck: Schedule,
}

impl Metadata {
    /// # Errors
    ///
    /// 数据库无法打开。
    pub fn new(platform: Platform) -> Result<Self, String> {
        let manifest = ModuleManifest::from_json(include_str!("../module.json"))
            .map_err(|error| error.to_string())?;
        let context = platform.context();
        let database = Database::open(context, &manifest).map_err(|error| error.to_string())?;
        Ok(Self {
            database,
            plugins: Plugins::new(&platform),
            plugin_host: PluginHost::new(&platform),
            plugin_changes: tokio::sync::Mutex::default(),
            global: Gate::default(),
            manifest,
            queued: Mutex::default(),
            restores: watch::Sender::new(0),
            outage_pause: PAUSE,
            recheck: Schedule::default(),
            platform,
        })
    }

    /// 缩短连不上的来源的暂停时间，供测试用。
    #[must_use]
    pub fn with_outage_pause(mut self, pause: Duration) -> Self {
        self.outage_pause = pause;
        self
    }

    /// 改变补查新集的时间，供测试用。
    #[must_use]
    pub fn with_recheck(mut self, first: Duration, interval: Duration) -> Self {
        self.recheck = Schedule { first, interval };
        self
    }

    pub(crate) fn queued(&self) -> MutexGuard<'_, BTreeMap<String, Request>> {
        self.queued.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn builtin_enabled(&self) -> bool {
        let config = self.platform.config().snapshot();
        config
            .boolean("enable_builtin_scraper_plugins")
            .unwrap_or(true)
    }

    /// 连同可用的刮削器一起读数据库。
    pub(crate) async fn read<T: Send + 'static>(
        &self,
        query: impl FnOnce(&ReadOnlyStore, &Scrapers) -> Result<T, QueryError> + Send + 'static,
    ) -> Result<(Scrapers, T), DatabaseError> {
        let builtin_enabled = self.builtin_enabled();
        self.database
            .read(move |store| {
                let scrapers = Scrapers::load(store, builtin_enabled)?;
                let found = query(store, &scrapers)?;
                Ok((scrapers, found))
            })
            .await
    }

    pub(crate) async fn library(
        &self,
        media_root: &str,
    ) -> Result<(Scrapers, Library), DatabaseError> {
        let media_root = media_root.to_owned();
        self.read(move |store, scrapers| scrapers.library(store, &media_root))
            .await
    }

    /// 请求指定的媒体库，必须存在并且启用。
    pub(crate) async fn enabled_library(
        &self,
        requested: &str,
    ) -> Result<(String, Scrapers, Library), Failure> {
        let media_root = sdk::enabled_library(&self.platform, &self.database, requested).await?;
        let (scrapers, library) = self.library(&media_root).await?;
        Ok((media_root, scrapers, library))
    }

    /// 执行 `work`；期间数据库被恢复时丢弃它并返回 `None`，因为它手里的影片 ID 已经作废。
    pub(crate) async fn until_restored<T>(&self, work: impl Future<Output = T>) -> Option<T> {
        let mut restores = self.restores.subscribe();
        tokio::select! {
            biased;
            _ = restores.changed() => None,
            result = work => Some(result),
        }
    }

    async fn on_event(self: Arc<Self>, event: EventEnvelope) -> Result<(), String> {
        let data = serde_json::Value::Object(event.data.clone());
        match event.kind {
            EventType::ScanCompleted => {
                let scan: ScanCompletedData = parse(data)?;
                let library = self.library(&scan.media_root).await;
                let (_, library) = library.map_err(|error| error.to_string())?;
                if library.scraper == NONE {
                    return Ok(());
                }
                let request = Request {
                    media_root: scan.media_root,
                    trigger: scan.trigger,
                };
                let started = self.start_library(request).await;
                started.map_err(|error| error.to_string())
            }
            EventType::LibrarySettingsChanged => {
                let changed: LibrarySettingsChangedData = parse(data)?;
                self.on_settings_changed(&changed.media_root).await
            }
            EventType::DatabaseRestored => {
                self.restores.send_modify(|count| *count += 1);
                self.queued().clear();
                tokio::spawn(Arc::clone(&self).settle_plugins());
                self.stop_scraping(None).await
            }
            _ => Ok(()),
        }
    }

    /// 刮削器改成 `none` 时停止刮削并清除已刮削的数据。
    async fn on_settings_changed(&self, media_root: &str) -> Result<(), String> {
        // 事件可能迟到，以数据库里现在的设置为准。
        let (_, library) = self.library(media_root).await.map_err(|e| e.to_string())?;
        if !library.configured || library.scraper != NONE {
            return Ok(());
        }
        self.queued().remove(media_root);
        self.stop_scraping(Some(media_root)).await?;
        self.clear(media_root, ClearReason::ScraperDisabled)
            .await
            .map_err(|error| error.to_string())
    }

    /// 取消刮削任务并等它们停下。`None` 表示所有媒体库。
    async fn stop_scraping(&self, media_root: Option<&str>) -> Result<(), String> {
        let scope = media_root.map(|media_root| format!("library:{media_root}"));
        let tasks = self.platform.tasks();
        let deadline = tokio::time::Instant::now() + STOP_WAIT;
        loop {
            let mut active = tasks.active(Some(KIND)).await.map_err(|e| e.to_string())?;
            active.retain(|task| scope.as_ref().is_none_or(|scope| task.scope == *scope));
            if active.is_empty() {
                return Ok(());
            }
            for task in active.iter().filter(|task| !task.cancel_requested) {
                tasks.cancel(&task.id).await.map_err(|e| e.to_string())?;
            }
            if tokio::time::Instant::now() > deadline {
                return Err("刮削任务还没有停下".to_owned());
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    async fn clear(&self, media_root: &str, reason: ClearReason) -> Result<(), sdk::StorageError> {
        let scope = library_scope(media_root)?;
        let args = ClearScraped {
            media_root: media_root.to_owned(),
            reason,
        };
        let name = CommandName::MetadataClearScraped.as_str();
        self.platform
            .storage()
            .with_lease(&scope, CLEAR_WAIT, |lease| async move {
                lease.command(name, args).await.map(drop)
            })
            .await
    }
}

fn parse<T: serde::de::DeserializeOwned>(data: serde_json::Value) -> Result<T, String> {
    serde_json::from_value(data).map_err(|error| error.to_string())
}

impl Module for Metadata {
    fn manifest(&self) -> &ModuleManifest {
        &self.manifest
    }

    fn routes(self: Arc<Self>) -> ModuleRoutes {
        Routes::new(&self.manifest, Arc::clone(&self))
            .add("metadata.library_clear", library_clear)
            .add("metadata.movie_rescrape", manual::movie_rescrape)
            .add("metadata.movie_manual_scrape", manual::movie_manual_scrape)
            .add("metadata.rescrape_folder", manual_folder::rescrape_folder)
            .add(
                "metadata.rescrape_folder_manual",
                manual_folder::rescrape_folder_manual,
            )
            .add(
                "metadata.apply_folder_scrape",
                manual_folder::apply_folder_scrape,
            )
            .add("metadata.search_scrape", search::search_scrape)
            .add("metadata.search_backdrops", search::search_backdrops)
            .add("metadata.alternative_covers", search::alternative_covers)
            .add("metadata.javdb_fetch", search::javdb_fetch)
            .add("metadata.scrapers", plugins_admin::scrapers)
            .add("metadata.scraper_plugins.list", plugins_admin::list)
            .add_with(
                "metadata.scraper_plugins.install",
                plugins_admin::install,
                |route| route.layer(DefaultBodyLimit::max(plugins_admin::MAX_UPLOAD)),
            )
            .add("metadata.scraper_plugins.enable", plugins_admin::enable)
            .add("metadata.scraper_plugins.disable", plugins_admin::disable)
            .add("metadata.scraper_plugins.delete", plugins_admin::delete)
            .add("metadata.folder_backdrops", passthrough::folder_backdrops)
            .add("metadata.tmdb_images", passthrough::images)
            .add("metadata.tmdb_videos", passthrough::videos)
            .add("metadata.tmdb_reviews", passthrough::reviews)
            .add("metadata.tmdb_keywords", passthrough::keywords)
            .add("metadata.release_dates", passthrough::release_dates)
            .add("metadata.person_detail", passthrough::person)
            .add("metadata.person_credits", passthrough::person_credits)
            .add("metadata.person_images", passthrough::person_images)
            .add("metadata.season_images", passthrough::season_images)
            .add("metadata.episode_images", passthrough::episode_images)
            .finish()
    }

    fn start(self: Arc<Self>) {
        let module = Arc::clone(&self);
        self.platform
            .tasks()
            .adopt_interrupted(KIND, move |task, stored| {
                let module = Arc::clone(&module);
                async move {
                    match serde_json::from_value(stored.payload) {
                        Ok(request) => module.run_library(task, request, stored.checkpoint).await,
                        Err(error) => {
                            tracing::error!(%error, "an interrupted scrape has no usable payload");
                            let _ = task.fail("任务参数无法识别，请重新扫描").await;
                        }
                    }
                }
            });
        tokio::spawn(Arc::clone(&self).settle_plugins());
        tokio::spawn(Arc::clone(&self).recheck_daily());
        // 放在同一条订阅里，才能按发生的先后处理。
        let types = [
            EventType::ScanCompleted,
            EventType::LibrarySettingsChanged,
            EventType::DatabaseRestored,
        ];
        let module = Arc::clone(&self);
        self.platform
            .events()
            .subscribe(&types, move |event| Arc::clone(&module).on_event(event));
    }
}

async fn library_clear(
    State(module): State<Arc<Metadata>>,
    body: JsonObject,
) -> Result<Response, Failure> {
    let requested = body.string("media_root").unwrap_or_default();
    let (media_root, _, _) = module.enabled_library(&requested).await?;
    module
        .clear(&media_root, ClearReason::ExplicitClear)
        .await?;
    let message = format!("Cleared scraped data for {media_root}");
    Ok(web::json(&json!({ "ok": true, "message": message })))
}
