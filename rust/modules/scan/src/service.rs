//! The module: its routes and what starts with it.

use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::State;
use axum::response::Response;
use mt_localmeta::{canonical_library, library_roots};
use mt_store::queries::watcher::registered_libraries;
use mt_store::queries::{get_library_settings, ScraperAvailability};
use sdk::web::{self, Failure, Params};
use sdk::{
    ClientError, Database, DatabaseError, Module, ModuleManifest, ModuleRoutes, Platform, Routes,
};
use serde_json::json;

use crate::jobs::Jobs;
use crate::{log, status};

pub struct Scan {
    manifest: ModuleManifest,
    pub(crate) platform: Platform,
    pub(crate) database: Database,
    pub(crate) jobs: Jobs,
}

/// What a scan needs to know about a library's settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LibrarySettings {
    pub enabled: bool,
    pub scraper: String,
}

impl Scan {
    pub fn new(platform: Platform) -> Result<Self, String> {
        let manifest = ModuleManifest::from_json(include_str!("../module.json"))
            .map_err(|error| error.to_string())?;
        let database =
            Database::open(platform.context(), &manifest).map_err(|error| error.to_string())?;
        Ok(Self {
            manifest,
            platform,
            database,
            jobs: Jobs::default(),
        })
    }

    /// The libraries on disk; Python looks them up again on every request, too.
    pub(crate) async fn library_roots(&self) -> Vec<String> {
        let config = self.platform.config().snapshot();
        let configured = config.string("media_root").filter(|dir| !dir.is_empty());
        let media_dir = configured
            .map(PathBuf::from)
            .or_else(|| self.platform.context().media_root.clone())
            .unwrap_or_default();
        web::blocking(move || library_roots(&media_dir)).await
    }

    /// `None` for a library without settings.
    pub(crate) async fn settings(
        &self,
        media_root: &str,
    ) -> Result<Option<LibrarySettings>, DatabaseError> {
        let config = self.platform.config().snapshot();
        let builtin = config.boolean("enable_builtin_scraper_plugins");
        let media_root = media_root.to_owned();
        let row = self.database.read(move |store| {
            let connection = store.connection();
            let available = ScraperAvailability::load(connection, builtin.unwrap_or(true))?;
            get_library_settings(connection, &media_root, &available)
        });
        Ok(row.await?.map(|row| LibrarySettings {
            enabled: row.integer("enabled").unwrap_or(1) != 0,
            scraper: row.text("scraper").unwrap_or("auto").to_owned(),
        }))
    }

    /// Whether the setup wizard has registered any library yet.
    pub(crate) async fn is_set_up(&self) -> Result<bool, DatabaseError> {
        let libraries = self
            .database
            .read(|store| registered_libraries(store.connection()));
        Ok(!libraries.await?.is_empty())
    }

    /// The library a manual scan is for (Python: `_require_enabled_media_root`).
    async fn requested_library(&self, requested: String) -> Result<String, Failure> {
        let roots = self.library_roots().await;
        let name = requested.clone();
        let found = web::blocking(move || canonical_library(&name, &roots)).await;
        let Some(media_root) = found else {
            tracing::warn!("media_root validation failed: unknown media_root='{requested}'");
            return Err(Failure::text(404, "media_root not found"));
        };
        let settings = self.settings(&media_root).await?;
        if settings.is_some_and(|settings| !settings.enabled) {
            tracing::warn!("media_root validation failed: disabled media_root='{media_root}'");
            return Err(Failure::text(400, "media_root disabled"));
        }
        Ok(media_root)
    }
}

impl Module for Scan {
    fn manifest(&self) -> &ModuleManifest {
        &self.manifest
    }

    fn routes(self: Arc<Self>) -> ModuleRoutes {
        Routes::new(&self.manifest, Arc::clone(&self))
            .add("scan.run", run)
            .add("scan.status", scan_status)
            .add("scan.log", scan_log)
            .finish()
    }

    fn start(self: Arc<Self>) {
        self.adopt_interrupted();
        self.subscribe();
    }
}

/// Starts scans and answers at once; progress is in the task list and `/api/scan/status`.
async fn run(State(scan): State<Arc<Scan>>, params: Params) -> Result<Response, Failure> {
    const TRIGGER: &str = "manual";
    let requested = params.string("media_root", "");
    let media_roots = if requested.is_empty() {
        scan.library_roots().await
    } else {
        vec![scan.requested_library(requested).await?]
    };
    let mut roots = Vec::new();
    for media_root in media_roots {
        let request = scan.request_scan(&media_root, TRIGGER).await?;
        roots.push(if request.queued {
            json!({
                "media_root": media_root,
                "queued": true,
                "trigger": TRIGGER,
                "task_id": request.task_id,
            })
        } else {
            json!({
                "media_root": media_root,
                "queued": false,
                "trigger": TRIGGER,
                "runs": 0,
                "total": 0,
                "removed": 0,
                "cleanup_skipped": null,
                "task_id": request.task_id,
            })
        });
    }
    Ok(web::json(
        &json!({ "total": 0, "roots": roots, "all_codes_count": 0 }),
    ))
}

async fn scan_status(State(scan): State<Arc<Scan>>, params: Params) -> Result<Response, Failure> {
    let media_root = params.string("media_root", "");
    let answer: Result<_, ClientError> = if media_root.is_empty() {
        status::all_libraries(&scan).await
    } else {
        status::one_library(&scan, &media_root).await
    };
    Ok(web::json(&answer?))
}

async fn scan_log(State(scan): State<Arc<Scan>>, mut params: Params) -> Result<Response, Failure> {
    let media_root = params.string("media_root", "");
    let lines = params.int("lines", 100);
    let lines = params.finish(lines)?;
    let data_dir = scan.platform.context().data_dir.clone().unwrap_or_default();
    let answer = web::blocking(move || log::read(&data_dir, &media_root, lines)).await;
    Ok(web::json(&answer))
}
