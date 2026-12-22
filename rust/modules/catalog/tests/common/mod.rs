//! 在夹具数据库的副本上挂载目录模块。直接打开原件会在 `fixtures/` 里留下 WAL 文件。

#![allow(dead_code)]

use std::path::{Path, PathBuf};

use catalog::Catalog;
use sdk::context::ModulePaths;
use sdk::testkit::{Reply, TestApp, TestWorld};
use serde_json::Value;

/// 金标数据库里的库（`/media/library`、`/media/library2`）在测试机上不存在，
/// 模块因此按“媒体根目录读不到”处理：接受请求里的库，目录树改用数据库里的库。
pub const NO_MEDIA: &str = "/nonexistent-media-root";

/// 仓库根目录。
pub fn repo() -> PathBuf {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    crate_dir.join("../../..").canonicalize().unwrap()
}

/// 录制金标的数据库。
pub fn golden_db() -> PathBuf {
    repo().join("fixtures/golden/catalog_queries/catalog_queries.db")
}

/// 在金标数据库上改了几行的变体，由 `fixtures/build_diff_fixtures.py` 生成。
pub fn variant_db(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// 数据库副本在 `world.dir()/browser.db`。
pub async fn world(db: &Path, media_root: impl Into<PathBuf>) -> TestWorld {
    let world = TestWorld::new("catalog").await;
    let copy = world.dir().join("browser.db");
    std::fs::copy(db, &copy).unwrap_or_else(|error| panic!("{}: {error}", db.display()));
    world.with_paths(ModulePaths {
        db_path: Some(copy),
        media_root: Some(media_root.into()),
        ..ModulePaths::default()
    })
}

pub async fn mount(world: &TestWorld) -> TestApp<Catalog> {
    world
        .mount(|platform| Catalog::new(platform).expect("the module starts"))
        .await
}

/// 金标数据库上的模块。
pub async fn golden() -> (TestWorld, TestApp<Catalog>) {
    let world = world(&golden_db(), NO_MEDIA).await;
    let app = mount(&world).await;
    (world, app)
}

/// 录制 HTTP 语料的环境：媒体根目录是相对路径 `fixtures`。
pub async fn corpus() -> (TestWorld, TestApp<Catalog>) {
    // 本测试程序里所有用例都用同一个工作目录。
    std::env::set_current_dir(repo()).unwrap();
    let world = world(&repo().join("fixtures/db/user-state.db"), "fixtures").await;
    let app = mount(&world).await;
    (world, app)
}

pub fn read_json(path: &Path) -> Value {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// HTTP 语料中属于本模块、带登录的请求，按录制顺序。
pub fn corpus_cases() -> Vec<Value> {
    let mut cases: Vec<Value> = ["normal", "boundary", "error"]
        .iter()
        .flat_map(|class| {
            let path = repo().join(format!("fixtures/http-corpus/{class}.jsonl"));
            let text = std::fs::read_to_string(path).unwrap();
            let lines: Vec<Value> = text
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            lines
        })
        .filter(|case| case["route_id"].as_str().unwrap().starts_with("catalog."))
        .filter(|case| case["request"]["auth"] == "app-basic")
        .collect();
    cases.sort_by_key(|case| case["seq"].as_i64());
    cases
}

/// 发送一条语料请求。
pub async fn replay(app: &TestApp<Catalog>, case: &Value) -> Reply {
    let request = &case["request"];
    let method = request["method"].as_str().unwrap().parse().unwrap();
    let query: Vec<(&str, &str)> = request["query"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str().unwrap()))
        .collect();
    let uri = uri(request["path"].as_str().unwrap(), &query);
    let body = request["body"].get("json").cloned();
    app.request(method, &uri, body).await
}

pub fn uri(path: &str, query: &[(&str, &str)]) -> String {
    let pairs: Vec<String> = query
        .iter()
        .map(|(key, value)| format!("{key}={}", sdk::web::percent_encode(value)))
        .collect();
    if pairs.is_empty() {
        return path.to_owned();
    }
    format!("{path}?{}", pairs.join("&"))
}

/// 去掉所有 `random_cover`：Python 随机选取，这里固定取第一张（DIFF-012）。
pub fn without_random_cover(mut value: Value) -> Value {
    match &mut value {
        Value::Object(members) => {
            members.remove("random_cover");
            for member in members.values_mut() {
                *member = without_random_cover(member.take());
            }
        }
        Value::Array(items) => {
            for item in items {
                *item = without_random_cover(item.take());
            }
        }
        _ => {}
    }
    value
}
