//! 媒体目录：浏览、搜索、编辑、库设置与健康检查。约束见 `README.md`。

#![forbid(unsafe_code)]

mod health;
mod read;
mod search;
mod tree;
mod write;

use std::convert::Infallible;
use std::sync::Arc;

use sdk::web::Failure;
use sdk::{Database, EventType, Libraries, Module, ModuleManifest, ModuleRoutes, Platform, Routes};

use search::TitleIndex;

/// 目录模块。
#[derive(Debug)]
pub struct Catalog {
    manifest: ModuleManifest,
    platform: Platform,
    database: Database,
    titles: TitleIndex,
}

impl Catalog {
    /// 打开数据库。清单无效或数据库读不了时返回原因。
    pub fn new(platform: Platform) -> Result<Self, String> {
        let manifest = ModuleManifest::from_json(include_str!("../module.json"))
            .map_err(|error| error.to_string())?;
        let database =
            Database::open(platform.context(), &manifest).map_err(|error| error.to_string())?;
        let titles = TitleIndex::new(platform.context().db_path.clone());
        Ok(Self {
            manifest,
            platform,
            database,
            titles,
        })
    }

    fn builtin_scrapers(&self) -> bool {
        let config = self.platform.config().snapshot();
        config
            .boolean("enable_builtin_scraper_plugins")
            .unwrap_or(true)
    }

    async fn libraries(&self) -> Libraries {
        Libraries::discover(&self.platform).await
    }

    async fn enabled_library(&self, requested: &str) -> Result<String, Failure> {
        sdk::enabled_library(&self.platform, &self.database, requested).await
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
            .add("catalog.loose_movies", read::loose_movies)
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
