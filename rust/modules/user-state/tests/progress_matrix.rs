//! `save_progress_matrix.json`：每次保存的结果和落库内容，写入由真实的 `mt-storaged` 执行。

use std::collections::BTreeMap;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use axum::http::Method;
use mt_auth::RootKey;
use mt_store::{open_and_migrate, open_readonly, ReadGrant};
use sdk::context::ModulePaths;
use sdk::testkit::{TestApp, TestWorld};
use sdk::{InternalClient, InternalToken};
use serde_json::{json, Value};
use user_state::UserState;

const SAVE: &str = "user_state.save_progress_with_watched";
/// `MT_INTERNAL_ROOT`，64 个十六进制数字。
const ROOT_KEY: &str = "0707070707070707070707070707070707070707070707070707070707070707";

/// 录制时用的影片：3 是没有观看记录的电影，13 是特殊集。
const MOVIE: i64 = 3;
const SPECIAL: i64 = 13;

struct Rig {
    world: TestWorld,
    app: TestApp<UserState>,
    storaged: Child,
}

impl Rig {
    async fn new() -> Self {
        let world = TestWorld::new("user-state").await;
        let data = world.dir().join("data");
        std::fs::create_dir(&data).unwrap();
        let golden = repo().join("fixtures/golden/catalog_queries/catalog_queries.db");
        std::fs::copy(golden, data.join("browser.db")).unwrap();
        let socket = world.dir().join("real-storaged.sock");
        let storaged = start_storaged(&socket, &data);

        let world = world.with_paths(ModulePaths {
            db_path: Some(data.join("browser.db")),
            ..ModulePaths::default()
        });
        let token = RootKey::parse(ROOT_KEY).unwrap().token("user-state", 1);
        let token = InternalToken::parse(&token).unwrap();
        let client = InternalClient::new(socket, token).with_identity("user-state@1");
        let runtime = tokio::runtime::Handle::current();
        world.storaged().on(SAVE, move |args| {
            let (path, body) = (format!("/cmd/{SAVE}"), json!({ "args": args }));
            let sent = client.json::<Value>(Method::POST, &path, Some(&body));
            // 替身在工作线程里调用，不能把它堵住。
            let answer = tokio::task::block_in_place(|| runtime.block_on(sent));
            Ok(answer.expect("storaged saves the progress")["result"].clone())
        });
        let app = world
            .mount(|platform| UserState::new(platform).expect("the module starts"))
            .await;
        Self {
            world,
            app,
            storaged,
        }
    }

    async fn save(&self, movie: i64, input: &Value) -> Value {
        let uri = format!("/api/progress/{movie}");
        let reply = self.app.post(&uri, input.clone()).await;
        assert_eq!(reply.status, 200);
        reply.json()
    }

    fn db(&self) -> PathBuf {
        self.world.dir().join("data/browser.db")
    }

    fn edit(&self, sql: &str) {
        let (db, _) = open_and_migrate(&self.db()).unwrap();
        db.execute_batch(sql).unwrap();
    }

    /// 影片的 `user_data` 与标签，与录制时的写法相同。
    fn state(&self, movie: i64) -> Value {
        let user_data = self.rows(&format!(
            "SELECT json_object('playback_position_ticks', playback_position_ticks,
               'play_count', play_count, 'is_favorite', is_favorite, 'played', played,
               'last_played_date', last_played_date, 'updated_at', updated_at)
             FROM user_data WHERE user_id = 'web' AND item_id = '{movie}'"
        ));
        let tags = self.rows(&format!(
            "SELECT json_object('tag', tag, 'created_at', created_at)
             FROM tags WHERE movie_id = {movie} ORDER BY tag"
        ));
        json!({ "user_data": user_data.first(), "tags": tags })
    }

    fn rows(&self, sql: &str) -> Vec<Value> {
        let store = open_readonly(&self.db(), ReadGrant::all_tables(["user_data", "tags"]));
        let store = store.unwrap();
        let mut statement = store.connection().prepare(sql).unwrap();
        let rows = statement.query_map([], |row| row.get::<_, String>(0));
        rows.unwrap()
            .map(|row| with_now(serde_json::from_str(&row.unwrap()).unwrap()))
            .collect()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = self.storaged.kill();
        let _ = self.storaged.wait();
    }
}

/// 夹具里的时间都早于 2025 年，比它新的只能是刚写入的。
fn with_now(mut row: Value) -> Value {
    for key in ["last_played_date", "updated_at", "created_at"] {
        if row[key].as_str().is_some_and(|time| time > "2025") {
            row[key] = json!("<now>");
        }
    }
    row
}

fn repo() -> PathBuf {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    crate_dir.join("../../..").canonicalize().unwrap()
}

/// 模块不能依赖服务 crate，所以 `CARGO_BIN_EXE_` 里没有 `mt-storaged`。
fn start_storaged(socket: &Path, data: &Path) -> Child {
    let mut build = Command::new(env!("CARGO"));
    build.args(["build", "--quiet", "-p", "storaged", "--bin", "mt-storaged"]);
    if !cfg!(debug_assertions) {
        build.arg("--release");
    }
    let built = build.current_dir(env!("CARGO_MANIFEST_DIR")).status();
    assert!(built.unwrap().success(), "cannot build mt-storaged");
    let program = Path::new(env!("CARGO_BIN_EXE_mod-user-state")).with_file_name("mt-storaged");
    let child = Command::new(program)
        .env_clear()
        .env("MT_SOCKET", socket)
        .env("MT_DATA_DIR", data)
        .env("MT_INTERNAL_ROOT", ROOT_KEY)
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while UnixStream::connect(socket).is_err() {
        assert!(Instant::now() < deadline, "storaged did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    child
}

#[tokio::test(flavor = "multi_thread")]
async fn every_recorded_save_matches() {
    let rig = Rig::new().await;
    let golden = repo().join("fixtures/golden/catalog_queries/save_progress_matrix.json");
    let golden = std::fs::read_to_string(golden).unwrap();
    let mut golden: BTreeMap<String, Value> = serde_json::from_str(&golden).unwrap();
    let forget = || {
        rig.edit(&format!(
            "DELETE FROM user_data WHERE item_id = '{MOVIE}'; DELETE FROM tags WHERE movie_id = {MOVIE};"
        ));
    };

    let special = golden.remove("special_ignored").unwrap();
    assert_eq!(rig.state(SPECIAL), special["before"]);
    let input = json!({ "position": 100, "duration": 1000 });
    assert_eq!(rig.save(SPECIAL, &input).await, special["result"]);
    assert_eq!(rig.state(SPECIAL), special["state"]);

    let missing = golden.remove("missing_movie").unwrap();
    let input = json!({ "position": 10, "duration": 100 });
    assert_eq!(rig.save(999_999, &input).await, missing["result"]);

    forget();
    let steps = golden.remove("play_count_progression").unwrap();
    for step in steps.as_array().unwrap() {
        let input = json!({ "position": step["position"], "duration": 1200 });
        assert_eq!(rig.save(MOVIE, &input).await, step["result"], "{input}");
        assert_eq!(rig.state(MOVIE), step["state"], "{input}");
    }

    // 看了不到 60 秒又没看完时，保留原来的最后观看时间。
    forget();
    let dates = golden.remove("last_played_date_rules").unwrap();
    let last_played =
        || json!({ "last_played_date": rig.state(MOVIE)["user_data"]["last_played_date"] });
    rig.save(MOVIE, &json!({ "position": 300, "duration": 1200 }))
        .await;
    assert_eq!(last_played(), dates["after_recent_true"]);
    rig.edit(&format!(
        "UPDATE user_data SET last_played_date = '2000-01-01 00:00:00' WHERE item_id = '{MOVIE}';"
    ));
    rig.save(MOVIE, &json!({ "position": 30, "duration": 1200 }))
        .await;
    assert_eq!(last_played(), dates["after_recent_false"]);

    assert_eq!(golden.len(), 10);
    for (name, case) in golden {
        forget();
        assert_eq!(
            rig.save(MOVIE, &case["input"]).await,
            case["result"],
            "{name}"
        );
        assert_eq!(rig.state(MOVIE), case["state"], "{name}");
    }
}
