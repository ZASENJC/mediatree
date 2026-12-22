use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::response::Response;
use mt_store::pyjson::Value;
use mt_store::queries::get_categories;
use sdk::web::{self, path_int, Failure, JsonObject};
use sdk::{
    CommandName, Database, EventEnvelope, EventType, Module, ModuleManifest, ModuleRoutes, NewTask,
    Platform, Routes, Started, StorageError, TaskHandle,
};
use serde_json::json;

pub struct Labels {
    manifest: ModuleManifest,
    platform: Platform,
    database: Database,
}

impl Labels {
    pub fn new(platform: Platform) -> Result<Self, String> {
        let manifest = ModuleManifest::from_json(include_str!("module.json"))
            .map_err(|error| error.to_string())?;
        let database =
            Database::open(platform.context(), &manifest).map_err(|error| error.to_string())?;
        Ok(Self {
            manifest,
            platform,
            database,
        })
    }
}

impl Module for Labels {
    fn manifest(&self) -> &ModuleManifest {
        &self.manifest
    }

    fn routes(self: Arc<Self>) -> ModuleRoutes {
        Routes::new(&self.manifest, Arc::clone(&self))
            .add("labels.categories", categories)
            .add("labels.add", add)
            .finish()
    }

    fn start(self: Arc<Self>) {
        let module = Arc::clone(&self);
        self.platform
            .events()
            .subscribe(&[EventType::ScanCompleted], move |event| {
                let module = Arc::clone(&module);
                async move { module.scan_completed(event).await }
            });
        let module = Arc::clone(&self);
        self.platform
            .tasks()
            .adopt_interrupted("labels.refresh", move |task, before| {
                let done = before.checkpoint["done"].as_u64().unwrap_or(0);
                Arc::clone(&module).refresh(task, done)
            });
    }
}

// 读路由
async fn categories(State(module): State<Arc<Labels>>) -> Result<Response, Failure> {
    let rows = module
        .database
        .read(|store| get_categories(store.connection()))
        .await?;
    let rows = rows.iter().map(|row| row.to_value()).collect();
    Ok(web::value(&Value::Array(rows)))
}

// 写路由
async fn add(
    State(module): State<Arc<Labels>>,
    Path(movie_id): Path<String>,
    body: JsonObject,
) -> Result<Response, Failure> {
    let movie_id = path_int("movie_id", &movie_id)?;
    let tag = body.string("tag").unwrap_or_default();
    if tag.is_empty() {
        return Err(Failure::text(400, "tag required"));
    }
    let args = json!({ "movie_id": movie_id, "tag": tag });
    let storage = module.platform.storage();
    storage
        .command(CommandName::CatalogTagsAdd.as_str(), args)
        .await?;
    Ok(web::json(&json!({ "ok": true })))
}

impl Labels {
    // 事件处理：可能重复收到同一事件，所以要幂等；耗时工作转成任务
    async fn scan_completed(self: Arc<Self>, event: EventEnvelope) -> Result<(), sdk::ClientError> {
        let new = NewTask::new("labels.refresh", event.key, "scan");
        if let Started::Created(task) = self.platform.tasks().start(new).await? {
            tokio::spawn(self.refresh(task, 0));
        }
        Ok(())
    }

    // 长任务：每完成一段就存检查点，进程被杀后从那里继续
    async fn refresh(self: Arc<Self>, task: TaskHandle, done: u64) {
        task.run(|task| async move {
            for movie_id in done + 1..=TOTAL {
                let args = json!({ "movie_id": movie_id, "tag": "已扫描" });
                let storage = self.platform.storage();
                storage
                    .command(CommandName::CatalogTagsAdd.as_str(), args)
                    .await?;
                task.progress(json!({ "current": movie_id, "total": TOTAL }));
                task.checkpoint(json!({ "done": movie_id })).await;
                tokio::time::sleep(STEP).await;
            }
            Ok::<_, StorageError>(json!({ "tagged": TOTAL }))
        })
        .await;
    }
}

const TOTAL: u64 = 20;
const STEP: Duration = Duration::from_millis(50);
