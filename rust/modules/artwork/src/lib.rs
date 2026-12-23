//! 封面、剧照、缩略图和背景图。约束见 `README.md`。

#![forbid(unsafe_code)]

mod background;
mod change;
mod cleanup;
mod download;
pub mod files;
mod flights;
mod internal;
pub mod keys;
pub mod picture;
mod read;
pub mod render;
mod resize;
mod snapshots;
mod stills;

use std::sync::Arc;
use std::time::Duration;

use axum::extract::DefaultBodyLimit;
use axum::routing::post;
use mt_net::Transport;
use mt_proc::Pool;
use mt_store::queries::artwork::{artwork_source, ArtworkSource};
use sdk::web::Failure;
use sdk::{
    ConfigSnapshot, Database, EventType, Module, ModuleManifest, ModuleRoutes, Platform, Routes,
};

use cleanup::Cleanup;
use download::Downloads;
use files::Files;
use render::Renderer;
use snapshots::Snapshots;
use stills::Stills;

/// 图片模块。
#[derive(Debug)]
pub struct Artwork {
    manifest: ModuleManifest,
    platform: Platform,
    database: Database,
    files: Files,
    renderer: Renderer,
    downloads: Downloads,
    stills: Stills,
    snapshots: Snapshots,
    cleanup: Cleanup,
}

impl Artwork {
    /// 打开数据库和下载通道。清单无效或数据库读不了时返回原因。
    pub fn new(platform: Platform) -> Result<Self, String> {
        let transport = mt_net::transport_from_env().map_err(|error| error.to_string())?;
        Self::with_transport(platform, transport)
    }

    /// 同 [`Artwork::new`]，指定下载通道。
    pub fn with_transport(
        platform: Platform,
        transport: Arc<dyn Transport>,
    ) -> Result<Self, String> {
        let manifest = ModuleManifest::from_json(include_str!("../module.json"))
            .map_err(|error| error.to_string())?;
        let context = platform.context();
        let database = Database::open(context, &manifest).map_err(|error| error.to_string())?;
        let data_dir = context.data_dir.clone().ok_or("MT_DATA_DIR is not set")?;
        let files = Files::new(data_dir);
        let ffmpeg = Pool::stills();
        let renderer = Renderer::new(ffmpeg.clone(), files.clone());
        Ok(Self {
            manifest,
            platform,
            database,
            downloads: Downloads::new(transport, files.clone(), renderer.clone()),
            stills: Stills::new(ffmpeg, files.clone()),
            snapshots: Snapshots::default(),
            cleanup: Cleanup::new(files.clone()),
            renderer,
            files,
        })
    }

    async fn movie(&self, movie_id: i64) -> Result<Option<ArtworkSource>, Failure> {
        let query =
            move |store: &mt_store::ReadOnlyStore| artwork_source(store.connection(), movie_id);
        Ok(self.database.read(query).await?)
    }
}

impl Module for Artwork {
    fn manifest(&self) -> &ModuleManifest {
        &self.manifest
    }

    fn routes(self: Arc<Self>) -> ModuleRoutes {
        Routes::new(&self.manifest, Arc::clone(&self))
            .add("artwork.cover", read::cover)
            .add("artwork.cached_cover", read::cached_cover)
            .add("artwork.continue_cover", read::continue_cover)
            .add("artwork.continue_cover_reset", read::reset_continue_cover)
            .add("artwork.episode_still", read::episode_still)
            .add("artwork.thumbnail", read::thumbnail)
            .add_with("artwork.movie_cover", change::movie_cover, |route| {
                route.layer(DefaultBodyLimit::max(change::MAX_UPLOAD))
            })
            .add("artwork.folder_cover", change::folder_cover)
            .add("artwork.folder_backdrop", change::folder_backdrop)
            .internal("/internal/artwork/fetch", post(internal::fetch))
            .internal(
                "/internal/artwork/folder-cover",
                post(internal::folder_cover),
            )
            .finish()
    }

    fn on_config_changed(&self, config: &ConfigSnapshot) {
        let hosts = config.values.get("plugin_image_hosts");
        let hosts = hosts.and_then(|hosts| hosts.as_array());
        let hosts = hosts.into_iter().flatten().filter_map(|host| host.as_str());
        self.downloads.allow(hosts);
    }

    fn start(self: Arc<Self>) {
        let events = self.platform.events();
        let module = Arc::clone(&self);
        events.subscribe(&[EventType::MetadataApplied], move |event| {
            let module = Arc::clone(&module);
            async move { module.metadata_applied(event).await }
        });
        let module = Arc::clone(&self);
        events.subscribe(&[EventType::PlaybackProgressSaved], move |event| {
            let module = Arc::clone(&module);
            async move { module.progress_saved(event) }
        });
        // 放在同一个订阅里，恢复备份与扫描完成的先后顺序才有保证。
        let types = [EventType::ScanCompleted, EventType::DatabaseRestored];
        let module = Arc::clone(&self);
        events.subscribe(&types, move |event| {
            let module = Arc::clone(&module);
            async move { module.library_changed(event).await }
        });
        tokio::spawn(Arc::clone(&self).take_snapshots());
        let files = self.files.clone();
        tokio::spawn(async move {
            // 刚被杀的进程留下的临时文件要过一分钟才能与正在写的区分开。
            for wait in [0, 90] {
                tokio::time::sleep(Duration::from_secs(wait)).await;
                let files = files.clone();
                sdk::web::blocking(move || files.sweep()).await;
            }
        });
    }
}
