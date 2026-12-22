//! 金标、录制的 HTTP 语料、进度写入与截图事件。

use std::path::{Path, PathBuf};

use axum::http::Method;
use sdk::context::ModulePaths;
use sdk::testkit::{Reply, TestApp, TestWorld};
use sdk::EventType;
use serde_json::{json, Value};
use user_state::UserState;

const SAVE: &str = "user_state.save_progress_with_watched";

fn repo() -> PathBuf {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    crate_dir.join("../../..").canonicalize().unwrap()
}

/// 在夹具数据库的副本上挂载模块；直接打开原件会在 `fixtures/` 里留下 WAL 文件。
async fn mount(db: &str, edit: impl FnOnce(Vec<u8>) -> Vec<u8>) -> (TestWorld, TestApp<UserState>) {
    let world = TestWorld::new("user-state").await;
    let copy = world.dir().join("browser.db");
    std::fs::write(&copy, edit(std::fs::read(repo().join(db)).unwrap())).unwrap();
    let world = world.with_paths(ModulePaths {
        db_path: Some(copy),
        ..ModulePaths::default()
    });
    let app = world
        .mount(|platform| UserState::new(platform).expect("the module starts"))
        .await;
    (world, app)
}

async fn golden() -> (TestWorld, TestApp<UserState>) {
    let db = "fixtures/golden/catalog_queries/catalog_queries.db";
    mount(db, |bytes| bytes).await
}

/// 最近观看只看 14 天内的记录，把录制时的日期改到将来，结果才不随运行日期变化。
const RECORDED: &str = "2026-10-20 20:57:00";
const SHIFTED: &str = "2126-10-20 20:57:00";

async fn corpus() -> (TestWorld, TestApp<UserState>) {
    let shift = |mut bytes: Vec<u8>| {
        let (from, to) = (RECORDED.as_bytes(), SHIFTED.as_bytes());
        for start in 0..bytes.len() - from.len() {
            if bytes[start..].starts_with(from) {
                bytes[start..start + to.len()].copy_from_slice(to);
            }
        }
        bytes
    };
    mount("fixtures/db/user-state.db", shift).await
}

fn read_json(path: PathBuf) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn assert_answer(reply: &Reply, status: u16, body: &str) {
    assert_eq!((reply.status.as_u16(), reply.text()), (status, body));
}

#[tokio::test]
async fn every_golden_dataset_matches() {
    let (_world, app) = golden().await;
    let cases = repo().join("rust/crates/mt-store/tests/fixtures/catalog/cases.json");
    let mut compared = 0;
    for case in read_json(cases)["cases"].as_array().unwrap() {
        let args = &case["args"];
        let uri = match case["kind"].as_str().unwrap() {
            "progress" => format!("/api/progress/{}", args["id"]),
            "recent" => {
                let pairs = args.as_object().into_iter().flatten();
                let query: Vec<_> = pairs
                    .map(|(key, value)| {
                        let text = value.as_str().map(str::to_owned);
                        format!("{key}={}", text.unwrap_or_else(|| value.to_string()))
                    })
                    .collect();
                format!("/api/recent-watched?{}", query.join("&"))
            }
            _ => continue,
        };
        let name = case["name"].as_str().unwrap();
        let expected = repo().join(format!("fixtures/golden/catalog_queries/{name}.json"));
        assert_eq!(app.get(&uri).await.json(), read_json(expected), "{name}");
        compared += 1;
    }
    assert_eq!(compared, 9);
}

/// 最近观看按当前时间筛选，所以固定的金标数据库上没有结果；这里补上录制时的相对日期。
///
/// DIFF-028：找下一集时不限制同季各集的日期，但只有 14 天内看完过一集的季才会去找。
#[tokio::test]
async fn the_next_episode_is_found_like_python() {
    let (world, app) = golden().await;
    let seed = |sql: &str| {
        let path = world.dir().join("browser.db");
        let (conn, _) = mt_store::open_and_migrate(&path).unwrap();
        conn.execute_batch(sql).unwrap();
    };
    seed(include_str!("recent_watched.sql"));
    let recorded = repo().join("fixtures/golden/catalog_queries/recent_watched_matrix.json");
    let recorded = read_json(recorded);
    for (name, query) in [
        ("recent_all", "limit=500"),
        ("recent_first_3", "limit=3"),
        ("recent_offset_2", "limit=3&offset=2"),
        ("recent_missing_root", "limit=50&media_root=/media/none"),
        ("recent_negative_limit", "limit=-5"),
        ("recent_zero_limit", "limit=0"),
    ] {
        let page = app.get(&format!("/api/recent-watched?{query}")).await;
        assert_eq!(page.json(), recorded[name], "{name}");
    }
    let all = recorded["recent_all"].to_string();
    assert!(all.contains("RW-S01E02") && !all.contains("OLD-S01E02"));

    // Python 对同样的数据只返回第 3 集，进度 70 秒。
    seed(
        "INSERT INTO movies (id, path, code, tmdb_id, tmdb_type, tmdb_season, tmdb_episode,
           duration, media_root) VALUES
           (901, '/l/1', 'L1', 9, 'tv', 1, 1, 1200, '/l'), (902, '/l/2', 'L2', 9, 'tv', 1, 2, 1200, '/l'),
           (903, '/l/3', 'L3', 9, 'tv', 1, 3, 1200, '/l'), (904, '/l/4', 'L4', 9, 'tv', 1, 4, 1200, '/l');
         INSERT INTO user_data (user_id, item_id, playback_position_ticks, played, last_played_date)
           VALUES ('web', 901, 12000000000, 1, datetime('now', '-1 day')),
           ('web', 902, 12000000000, 1, datetime('now', '-20 days')),
           ('web', 903, 700000000, 0, datetime('now', '-20 days'));",
    );
    let page = app.get("/api/recent-watched?media_root=/l").await.json();
    assert_eq!(page["total"], 1);
    let next = &page["movies"][0];
    assert_eq!(
        (&next["id"], &next["playback_position"]),
        (&json!(903), &json!(70.0))
    );
}

/// 写请求由替身回答录制的结果，这里核对的是状态码和逐字节的响应。
#[tokio::test]
async fn every_recorded_request_matches() {
    let (world, app) = corpus().await;
    let mut compared = 0;
    for class in ["normal", "boundary", "error"] {
        let path = repo().join(format!("fixtures/http-corpus/{class}.jsonl"));
        for line in std::fs::read_to_string(path).unwrap().lines() {
            let case: Value = serde_json::from_str(line).unwrap();
            let id = case["case_id"].as_str().unwrap();
            if !id.starts_with("user_state.") || case["request"]["auth"] != "app-basic" {
                continue;
            }
            let request = &case["request"];
            let expected = case["response"]["body"]["text"].as_str().unwrap();
            if let Ok(result) = serde_json::from_str::<Value>(expected) {
                world.storaged().respond(SAVE, result);
            }
            let query: Vec<_> = request["query"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(key, value)| {
                    let value = sdk::web::percent_encode(value.as_str().unwrap());
                    format!("{key}={value}")
                })
                .collect();
            let path = request["path"].as_str().unwrap();
            let uri = format!("{path}?{}", query.join("&"));
            let method: Method = request["method"].as_str().unwrap().parse().unwrap();
            let reply = app
                .request(method, &uri, request["body"].get("json").cloned())
                .await;
            if id == "user_state.progress.save.bad-position" {
                // Python 回 500（DIFF-052）。
                assert_answer(&reply, 400, r#"{"detail":"播放进度和时长必须是数字"}"#);
            } else {
                assert_eq!(case["response"]["status"], reply.status.as_u16(), "{id}");
                let actual = reply.text().replace(SHIFTED, RECORDED);
                assert_eq!(actual, expected, "{id}");
            }
            compared += 1;
        }
    }
    assert_eq!(compared, 10);
}

/// DIFF-022：`stopped` 可以传，但不影响写入。
#[tokio::test]
async fn numbers_are_converted_like_python() {
    let (world, app) = golden().await;
    world.storaged().respond(SAVE, json!({ "ok": true }));
    let zero = json!({ "movie_id": 1, "position": 0.0 });
    let cases = [
        (json!({}), zero.clone()),
        (json!({ "position": null, "duration": null }), zero.clone()),
        (json!({ "position": "" }), zero.clone()),
        (json!({ "stopped": true }), zero.clone()),
        (json!({ "stopped": [1] }), zero),
        (
            json!({ "position": " 1.5e2 ", "duration": 0 }),
            json!({ "movie_id": 1, "position": 150.0, "duration": 0.0 }),
        ),
        (
            json!({ "position": true, "duration": "90" }),
            json!({ "movie_id": 1, "position": 1.0, "duration": 90.0 }),
        ),
    ];
    for (body, args) in cases {
        assert_eq!(app.post("/api/progress/1", body).await.status, 200);
        assert_eq!(world.storaged().args_of(SAVE).pop().unwrap(), args);
    }
    let sent = world.storaged().commands().len();
    for body in [
        json!({ "position": [1] }),
        json!({ "position": "nan" }),
        json!({ "position": 1, "duration": "x" }),
        json!({ "position": 1, "duration": { "a": 1 } }),
    ] {
        assert_eq!(app.post("/api/progress/1", body).await.status, 400);
    }
    assert_eq!(world.storaged().commands().len(), sent);
}

/// 金标数据库里 1 是电影，4 是 TMDB 剧集，8 只有本地集号，13 是特殊集。
#[tokio::test]
async fn only_unfinished_movies_ask_for_a_snapshot() {
    let (world, app) = golden().await;
    let save = async |movie: i64, snapshot: bool, result: Value| {
        world.storaged().respond(SAVE, result.clone());
        let body = json!({ "position": 600, "snapshot": snapshot });
        let reply = app.post(&format!("/api/progress/{movie}"), body).await;
        assert_eq!(reply.json(), result);
        world.host().published().len()
    };
    let watching = |position: f64| {
        json!({
            "ok": true, "played": false, "position": position, "duration": 8160.0,
            "progress_percent": 7.0,
        })
    };
    assert_eq!(save(1, false, watching(600.0)).await, 0);
    assert_eq!(save(1, true, watching(60.0)).await, 0);
    let mut finished = watching(8000.0);
    finished["played"] = json!(true);
    assert_eq!(save(1, true, finished).await, 0);
    let missing = json!({ "ok": false, "error": "Movie not found" });
    assert_eq!(save(999_999, true, missing).await, 0);
    for movie in [4, 8, 13] {
        assert_eq!(save(movie, true, watching(600.0)).await, 0, "{movie}");
    }

    assert_eq!(save(1, true, watching(600.0)).await, 1);
    let event = world.host().published().pop().unwrap();
    assert_eq!(event.kind, EventType::PlaybackProgressSaved);
    assert_eq!(event.key, "library:/media/library");
    let data = json!({ "movie_id": 1, "position": 600.0, "played": false, "duration": 8160.0 });
    assert_eq!(json!(event.data), data);

    world.host().set_down(true);
    save(1, true, watching(600.0)).await;
}

#[tokio::test]
async fn an_unsaved_progress_is_never_confirmed() {
    let (world, app) = golden().await;
    world.storaged().set_down(true);
    let reply = app.post("/api/progress/1", json!({ "position": 5 })).await;
    let body = r#"{"detail":"存储服务暂不可用","code":"storage_unavailable"}"#;
    assert_answer(&reply, 503, body);
}

/// 作为独立进程运行：确认过的写入已经到达 storaged，`kill -9` 后新一代继续服务。
#[tokio::test]
async fn a_killed_process_loses_no_confirmed_progress() {
    let (world, _) = golden().await;
    let saved = json!({ "ok": true, "played": false, "position": 600.0 });
    world.storaged().respond(SAVE, saved);
    let program = env!("CARGO_BIN_EXE_mod-user-state");
    let mut first = world.spawn(program, 1);
    first.wait_ready().await;
    let request = axum::http::Request::post("/api/progress/1")
        .header("content-type", "application/json")
        .body(r#"{"position":600}"#.into())
        .unwrap();
    assert_eq!(first.send(request).await.status, 200);
    let before = first.get("/api/progress/2").await;
    first.kill();
    assert_eq!(world.storaged().args_of(SAVE).len(), 1);

    let mut second = world.spawn(program, 2);
    second.wait_ready().await;
    let after = second.get("/api/progress/2").await;
    assert_eq!(after.status, 200);
    assert_eq!(after.text(), before.text());
    assert!(second.terminate().await.success(), "{}", second.logs());
}
