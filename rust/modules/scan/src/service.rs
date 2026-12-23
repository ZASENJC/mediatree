//! The module: its routes and what starts with it.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::response::Response;
use mt_store::queries::watcher::registered_libraries;
use mt_store::queries::{get_library_settings, ScraperAvailability};
use sdk::web::{self, Failure, Params};
use sdk::{
    ClientError, Database, DatabaseError, Libraries, Module, ModuleManifest, ModuleRoutes,
    Platform, Routes,
};
use serde_json::{json, Value};
use tokio::time::{timeout_at, Instant};

use crate::jobs::{Accepted, Jobs};
use crate::{log, status};

const TRIGGER: &str = "manual";
/// How many seconds a request may wait for its scans.
const MAX_WAIT: i64 = 5;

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

    /// The libraries on disk, looked up again every time.
    pub(crate) async fn library_roots(&self) -> Vec<String> {
        Libraries::discover(&self.platform).await.roots().to_vec()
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

/// Starts scans and answers when they are done, but after `wait` seconds at the latest. They
/// go on in any case; progress is in the task list and `/api/scan/status`.
async fn run(State(scan): State<Arc<Scan>>, mut params: Params) -> Result<Response, Failure> {
    let requested = params.string("media_root", "");
    let wait = params.int("wait", MAX_WAIT);
    let wait = params.finish(wait)?.clamp(0, MAX_WAIT);
    let deadline = Instant::now() + Duration::from_secs(wait.unsigned_abs());
    let media_roots = if requested.is_empty() {
        scan.library_roots().await
    } else {
        vec![sdk::enabled_library(&scan.platform, &scan.database, &requested).await?]
    };
    let start = {
        let scan = Arc::clone(&scan);
        async move {
            let mut accepted = Vec::new();
            for media_root in media_roots {
                let request = scan.request_scan(&media_root, TRIGGER).await?;
                accepted.push((media_root, request));
            }
            Ok::<_, ClientError>(accepted)
        }
    };
    // Not dropped halfway if the client goes away: nobody would run the task.
    let accepted = tokio::spawn(start)
        .await
        .map_err(|_| Failure::internal())??;
    let mut roots = Vec::new();
    for (media_root, request) in accepted {
        let result = scan.result_of(&media_root, &request.task_id);
        let result = timeout_at(deadline, result).await.ok().flatten();
        roots.push(answer(&media_root, request, result));
    }
    let totals = roots.iter().filter_map(|root| root["total"].as_u64());
    let total: u64 = totals.sum();
    Ok(web::json(
        &json!({ "total": total, "roots": roots, "all_codes_count": total }),
    ))
}

/// For one library; `result` is that of the finished scan.
fn answer(media_root: &str, request: Accepted, result: Option<Value>) -> Value {
    let mut answer = match result {
        Some(result) => result,
        None if request.queued => json!({ "media_root": media_root, "trigger": TRIGGER }),
        None => json!({
            "media_root": media_root,
            "trigger": TRIGGER,
            "runs": 0,
            "total": 0,
            "removed": 0,
            "cleanup_skipped": null,
        }),
    };
    answer["queued"] = request.queued.into();
    answer["task_id"] = request.task_id.into();
    answer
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
