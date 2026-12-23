//! 测试环境：内存版 host、真实的 `mt-storaged`、按录制回答的刮削插件。

#![allow(dead_code)]

mod installation;
mod plugin_host;
mod plugins;
mod storaged;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::routing::post;
use axum::{Json, Router};
use contracts::events::EventType;
use metadata::Metadata;
use mt_store::{ReadGrant, Row};
use sdk::context::ModulePaths;
use sdk::testkit::{TestApp, TestWorld};
use sdk::{Task, TaskState};
use serde_json::{json, Map, Value};
use storage_api::CommandName;

#[allow(unused_imports)]
pub use installation::{component, Installation, TOKEN};
#[allow(unused_imports)]
pub use plugin_host::PluginHost;
#[allow(unused_imports)]
pub use plugins::{fail, found, nothing, resolved, Plugins};
pub use storaged::Storaged;

pub fn repository() -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    root.canonicalize().unwrap()
}

pub fn golden(name: &str) -> Value {
    let path = repository().join("fixtures/golden").join(name);
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

/// 数据库的初始内容，在 storaged 启动之前写入。
#[derive(Default, Clone)]
pub struct Seed(Vec<String>);

impl Seed {
    pub fn insert(mut self, table: &str, columns: &Value) -> Self {
        let columns = columns.as_object().unwrap();
        let names: Vec<_> = columns.keys().map(|name| format!("\"{name}\"")).collect();
        let values: Vec<_> = columns.values().map(literal).collect();
        self.0.push(format!(
            "INSERT INTO {table} ({}) VALUES ({})",
            names.join(","),
            values.join(",")
        ));
        self
    }

    pub fn library(self, media_root: &str, scraper: &str) -> Self {
        let row = json!({ "media_root": media_root, "scraper": scraper, "enabled": 1 });
        self.insert("library_settings", &row)
    }

    /// 已启用的上传插件。
    pub fn plugin(self, name: &str, entrypoint: &str) -> Self {
        let row = json!({
            "name": name, "version": "1.0.0", "label": name, "enabled": 1, "builtin": 0,
            "entrypoint": entrypoint, "class_name": "", "installed_path": "",
        });
        self.insert("scraper_plugins", &row)
    }

    /// 目录里的一部影片，`extra` 是其他列。
    pub fn movie(self, media_root: &str, folder: &str, file: &str, extra: &Value) -> Self {
        let mut row = json!({
            "path": format!("{media_root}/{folder}/{file}"),
            "code": "X-01",
            "folder_levels": folder,
            "media_root": media_root,
            "local_metadata": "{}",
            "content_role": "main",
        });
        for (name, value) in extra.as_object().unwrap() {
            row[name] = value.clone();
        }
        self.insert("movies", &row)
    }

    /// 金标数据集里带参数的语句。
    pub fn statement(mut self, sql: &str, params: &[Value]) -> Self {
        let mut params = params.iter();
        let parts: Vec<_> = sql.split('?').collect();
        let mut filled = parts[0].to_owned();
        for part in &parts[1..] {
            filled.push_str(&literal(params.next().unwrap()));
            filled.push_str(part);
        }
        self.0.push(filled);
        self
    }

    pub fn write(&self, database: &Path) {
        let (connection, _) = mt_store::open_and_migrate(database).unwrap();
        for sql in &self.0 {
            let done = connection.execute(sql, []);
            done.unwrap_or_else(|error| panic!("{sql}: {error}"));
        }
    }
}

fn literal(value: &Value) -> String {
    match value {
        Value::Null => "NULL".to_owned(),
        Value::String(text) => format!("'{}'", text.replace('\'', "''")),
        other => other.to_string(),
    }
}

pub struct Rig {
    pub world: TestWorld,
    pub storaged: Arc<Storaged>,
    pub plugins: Plugins,
    database: PathBuf,
}

pub type Movies = BTreeMap<String, Map<String, Value>>;

/// storaged 拒绝多带或少带租约的命令，替身不检查。
impl Drop for Rig {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        for command in self.world.storaged().commands() {
            let needs_lease = CommandName::parse(&command.name).unwrap().requires_lease();
            assert_eq!(command.scope.is_some(), needs_lease, "{}", command.name);
        }
    }
}

impl Rig {
    /// 空数据库加上 `seed`。
    pub async fn new(seed: Seed) -> Self {
        Self::build(None, seed, PathBuf::from("/media")).await
    }

    pub async fn build(copy_of: Option<&Path>, seed: Seed, media_root: PathBuf) -> Self {
        let world = TestWorld::new("metadata").await;
        let data = world.dir().join("data");
        fs::create_dir(&data).unwrap();
        let database = data.join("browser.db");
        if let Some(original) = copy_of {
            fs::copy(original, &database).unwrap();
        }
        seed.write(&database);
        let storaged = Storaged::start(world.dir(), &data);
        storaged.serve(world.storaged());
        let plugins = Plugins::new(world.dir());
        plugins.replay(world.host());
        let world = world.with_paths(ModulePaths {
            db_path: Some(database.clone()),
            data_dir: Some(data),
            media_root: Some(media_root),
            ..ModulePaths::default()
        });
        Self {
            world,
            storaged,
            plugins,
            database,
        }
    }

    pub fn data(&self) -> PathBuf {
        self.world.dir().join("data")
    }

    pub async fn app(&self) -> TestApp<Metadata> {
        let build = |platform| Metadata::new(platform).unwrap();
        self.world.mount(build).await
    }

    /// artwork 存封面的目录，默认不存在。
    pub fn covers(&self) -> PathBuf {
        self.data().join("covers")
    }

    /// 其他模块对数据库的修改。
    pub fn edit(&self, sql: &str) {
        edit(&self.database, sql);
    }

    /// 能下载任何图片的 artwork 替身。
    pub fn artwork(&self) {
        let fetch = |Json(request): Json<Value>| async move {
            let name = request["url"].as_str().unwrap().rsplit('/').next().unwrap();
            Json(json!({ "key": "0011223344556677", "path": format!("/stills/{name}") }))
        };
        let router = Router::new().route("/internal/artwork/fetch", post(fetch));
        self.world.host().provide("artwork.fetch@1", router);
    }

    pub fn scanned(&self, media_root: &str, trigger: &str) {
        let data = json!({
            "media_root": media_root, "trigger": trigger, "total": 1, "removed": 0,
            "cleanup_skipped": null,
        });
        let key = format!("library:{media_root}");
        self.world.host().emit(EventType::ScanCompleted, &key, data);
    }

    /// 等第 `count` 个刮削任务结束。
    pub async fn finished(&self, count: usize) -> Task {
        let host = self.world.host();
        let ended = |task: &Task| {
            use TaskState::{Cancelled, Done, Failed};
            matches!(task.state, Done | Failed | Cancelled)
        };
        // 录制时要等真实插件编译，所以比 `eventually` 宽松。
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let tasks = host.tasks();
            if tasks.len() >= count && tasks.iter().all(ended) {
                break;
            }
            assert!(Instant::now() < deadline, "scraping goes on: {tasks:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        host.tasks().remove(count - 1)
    }

    /// 每部影片的全部列，按路径。
    pub fn movies(&self) -> Movies {
        movies(&self.database)
    }

    pub fn rows(&self, table: &str) -> Vec<Map<String, Value>> {
        rows(&self.database, table)
    }

    /// 发布过的 `metadata.applied`。
    pub fn applied(&self) -> Vec<Value> {
        let events = self.world.host().published();
        let applied = events
            .into_iter()
            .filter(|event| event.kind == EventType::MetadataApplied);
        applied.map(|event| Value::Object(event.data)).collect()
    }
}

pub fn edit(database: &Path, sql: &str) {
    let (connection, _) = mt_store::open_and_migrate(database).unwrap();
    assert!(connection.execute(sql, []).unwrap() > 0, "{sql}");
}

pub fn movies(database: &Path) -> Movies {
    let rows = rows(database, "movies").into_iter();
    rows.map(|row| (row["path"].as_str().unwrap().to_owned(), row))
        .collect()
}

fn rows(database: &Path, table: &str) -> Vec<Map<String, Value>> {
    let grant = ReadGrant::all_tables([table]);
    let store = mt_store::open_readonly(database, grant).unwrap();
    let sql = format!("SELECT * FROM {table}");
    let mut statement = store.connection().prepare(&sql).unwrap();
    let rows = statement.query_map([], Row::read_all).unwrap();
    rows.map(|row| match sdk::web::to_json(&row.unwrap().to_value()) {
        Value::Object(row) => row,
        other => panic!("{other}"),
    })
    .collect()
}

/// 变化的列，与金标的 `movies_delta_by_path` 同样的形状。
pub fn delta(before: &Movies, after: &Movies) -> BTreeMap<String, Map<String, Value>> {
    let mut changed = BTreeMap::new();
    for (path, row) in after {
        let old = &before[path];
        let columns: Map<_, _> = row
            .iter()
            .filter(|(name, value)| old[*name] != **value)
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        if !columns.is_empty() {
            changed.insert(path.clone(), columns);
        }
    }
    changed
}
