//! 媒体目录：浏览、搜索、编辑、库设置与健康检查。约束见 `README.md`。

#![forbid(unsafe_code)]

mod health;
mod libraries;
mod read;
mod search;
mod tree;
mod write;

use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::Arc;

use mt_store::queries::{get_library_settings, ScraperAvailability};
use sdk::web::{self, Failure};
use sdk::{Database, EventType, Module, ModuleManifest, ModuleRoutes, Platform, Routes};

use libraries::Libraries;
use search::TitleIndex;

const DEFAULT_MEDIA_ROOT: &str = "/media";

/// 目录模块。
#[derive(Debug)]
pub struct Catalog {
    manifest: ModuleManifest,
    platform: Platform,
    database: Database,
    titles: TitleIndex,
    working_dir: PathBuf,
}

impl Catalog {
    /// 打开数据库。清单无效或数据库读不了时返回原因。
    pub fn new(platform: Platform) -> Result<Self, String> {
        let manifest = ModuleManifest::from_json(include_str!("../module.json"))
            .map_err(|error| error.to_string())?;
        let database =
            Database::open(platform.context(), &manifest).map_err(|error| error.to_string())?;
        let titles = TitleIndex::new(platform.context().db_path.clone());
        let working_dir = std::env::current_dir().map_err(|error| error.to_string())?;
        Ok(Self {
            manifest,
            platform,
            database,
            titles,
            working_dir,
        })
    }

    fn media_root(&self) -> String {
        let config = self.platform.config().snapshot();
        let from_env = || {
            let path = self.platform.context().media_root.as_ref()?;
            Some(path.to_string_lossy().into_owned())
        };
        config
            .string("media_root")
            .map(str::to_owned)
            .or_else(from_env)
            .unwrap_or_else(|| DEFAULT_MEDIA_ROOT.to_owned())
    }

    fn builtin_scrapers(&self) -> bool {
        let config = self.platform.config().snapshot();
        config
            .boolean("enable_builtin_scraper_plugins")
            .unwrap_or(true)
    }

    /// 媒体根目录下的库。每次重新列目录，新挂载的库马上可见，与 Python 相同。
    async fn libraries(&self) -> Libraries {
        let base = self.media_root();
        let working_dir = self.working_dir.clone();
        web::blocking(move || Libraries::discover(base, working_dir)).await
    }

    /// `_require_enabled_media_root`：返回规范写法，未知或停用的库被拒绝。
    async fn enabled_library(&self, requested: &str) -> Result<String, Failure> {
        if requested.is_empty() {
            return Err(Failure::text(400, "media_root required"));
        }
        let libraries = self.libraries().await;
        let raw = requested.to_owned();
        let (known, canonical) = web::blocking(move || {
            let canonical = libraries.canonical(&raw);
            (!libraries.roots.is_empty(), canonical)
        })
        .await;
        if known && canonical.is_none() {
            tracing::warn!(media_root = requested, "请求了未知的媒体库");
            return Err(Failure::text(404, "media_root not found"));
        }
        let media_root = canonical.unwrap_or_else(|| requested.to_owned());
        let wanted = media_root.clone();
        let settings = self
            .database
            .read(move |store| {
                let scrapers = ScraperAvailability::default();
                get_library_settings(store.connection(), &wanted, &scrapers)
            })
            .await?;
        if settings.is_some_and(|row| row.integer("enabled") == Some(0)) {
            tracing::warn!(media_root, "请求了已停用的媒体库");
            return Err(Failure::text(400, "media_root disabled"));
        }
        Ok(media_root)
    }
}

impl Module for Catalog {
    fn manifest(&self) -> &ModuleManifest {
        &self.manifest
    }

    fn routes(self: Arc<Self>) -> ModuleRoutes {
        Routes::new(&self.manifest, Arc::clone(&self))
            .add("catalog.setup_status", read::setup_status)
            .add("catalog.library_settings.list", read::library_settings)
            .add("catalog.folders", read::folders)
            .add("catalog.search", search::search)
            .add("catalog.movies", read::movies)
            .add("catalog.favorites", read::favorites)
            .add("catalog.detail", read::detail)
            .add("catalog.folder_specials.get", read::folder_specials)
            .add("catalog.media_roots", read::media_roots)
            .add("catalog.library_passwords.list", read::library_passwords)
            .add("catalog.library_verify", read::library_verify)
            .add("catalog.categories.list", read::categories)
            .add("catalog.review_queue.list", read::review_queue)
            .add("catalog.library_health", health::library_health)
            .add("catalog.setup_save", write::setup_save)
            .add("catalog.library_settings.save", write::library_settings)
            .add("catalog.folder_edit", write::folder_edit)
            .add("catalog.folder_delete", write::folder_delete)
            .add("catalog.folder_watched", write::folder_watched)
            .add("catalog.folder_specials.save", write::folder_specials)
            .add("catalog.movie_edit", write::movie_edit)
            .add("catalog.movie_delete", write::movie_delete)
            .add("catalog.library_passwords.save", write::library_password)
            .add("catalog.categories.create", write::category_create)
            .add("catalog.categories.update", write::category_update)
            .add("catalog.categories.delete", write::category_delete)
            .add("catalog.movie_tags.add", write::tag_add)
            .add("catalog.movie_tags.remove", write::tag_remove)
            .add("catalog.review_queue.approve", write::review_approve)
            .add("catalog.review_queue.clear", write::review_clear)
            .finish()
    }

    fn start(self: Arc<Self>) {
        let module = Arc::clone(&self);
        self.platform
            .events()
            .subscribe(&[EventType::DatabaseRestored], move |_| {
                module.titles.clear();
                std::future::ready(Ok::<_, Infallible>(()))
            });
    }
}
