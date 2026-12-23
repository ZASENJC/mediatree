//! 取消、中断续跑、上游故障和恢复备份。

mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use contracts::events::EventType;
use metadata::Metadata;
use sdk::testkit::eventually;
use sdk::TaskState;
use serde_json::{json, Value};
use support::{fail, found, nothing, resolved, PluginHost, Rig, Seed};

const ROOT: &str = "/media/library";
const APPLY: &str = "metadata.apply_scraped";
const PROGRAM: &str = env!("CARGO_BIN_EXE_mod-metadata");

/// 每个目录一部影片，目录名是 `Show 000` 这样的编号。
fn many(count: usize) -> Seed {
    let seed = Seed::default().library(ROOT, "tmdb_movie");
    (0..count).fold(seed, |seed, n| {
        seed.movie(ROOT, &format!("Show {n:03}"), "movie.mkv", &json!({}))
    })
}

/// 精确命中，标题和 ID 由目录名决定。
fn exact(call: &Value) -> axum::response::Response {
    let name = call["input"]["search_name"].as_str().unwrap();
    let id: String = name.chars().filter(char::is_ascii_digit).collect();
    let fields = json!({
        "title": format!("片 {id}"), "source-id": id, "scraper-source": "tmdb",
        "tmdb-id": id.parse::<i64>().unwrap() + 1, "tmdb-type": "movie",
        "cover-remote": format!("https://image.tmdb.org/{id}.jpg"),
    });
    resolved(fields, true, false)
}

fn folders(rig: &Rig) -> Vec<String> {
    let applied = rig.world.storaged().args_of(APPLY);
    let folder = |args: &Value| args["folder_levels"].as_str().unwrap().to_owned();
    let mut folders: Vec<_> = applied.iter().map(folder).collect();
    folders.sort();
    folders
}

fn untitled(rig: &Rig) -> usize {
    let movies = rig.movies();
    movies
        .values()
        .filter(|movie| movie["title"].is_null())
        .count()
}

/// 每次应答前等一会儿的 TMDB 插件。
fn slow_tmdb(rig: &Rig, delay: Duration) {
    rig.plugins
        .provide(rig.world.host(), "tmdb", move |call| async move {
            tokio::time::sleep(delay).await;
            exact(&call)
        });
}

#[tokio::test(flavor = "multi_thread")]
async fn a_killed_process_leaves_nothing_to_redo() {
    let rig = Rig::new(many(60)).await;
    slow_tmdb(&rig, Duration::from_millis(60));
    let mut first = rig.world.spawn(PROGRAM, 1);
    first.wait_ready().await;
    rig.scanned(ROOT, "startup");
    eventually("some folders are written", || folders(&rig).len() > 10).await;
    first.kill();
    let before = folders(&rig).len();
    assert!(before < 60, "killed too late");
    // 用户趁这时改了几部已经写好的影片。
    let written = folders(&rig);
    let edited =
        [&written[0], &written[before - 1]].map(|folder| format!("{ROOT}/{folder}/movie.mkv"));
    for path in &edited {
        rig.edit(&format!(
            "UPDATE movies SET title='我改的标题', genre='我的分类' WHERE path='{path}'"
        ));
    }

    rig.world.host().interrupt_tasks();
    let mut second = rig.world.spawn(PROGRAM, 2);
    second.wait_ready().await;
    let task = rig.finished(1).await;
    assert_eq!(task.state, TaskState::Done, "{:?}", task.error);
    assert_eq!(task.result["success"], 60, "{}", task.result);
    assert_eq!(untitled(&rig), 0);
    let mut written = folders(&rig);
    written.dedup();
    assert_eq!(
        written.len(),
        folders(&rig).len(),
        "no folder is written twice"
    );
}

/// 命令执行完、应答还没收到时被杀，是最容易重复写的时刻。
#[tokio::test(flavor = "multi_thread")]
async fn a_commit_without_an_answer_is_recognised() {
    let rig = Rig::new(many(5)).await;
    rig.plugins
        .script(rig.world.host(), "tmdb", |call| Some(exact(call)));
    let mut first = rig.world.spawn(PROGRAM, 1);
    first.wait_ready().await;
    let storaged = Arc::clone(&rig.storaged);
    let delay = Duration::from_secs(1);
    rig.world.storaged().on(APPLY, move |args| {
        let command = storage_api::CommandName::MetadataApplyScraped;
        tokio::task::block_in_place(|| {
            let answer = storaged.run(command, args);
            std::thread::sleep(delay);
            answer
        })
    });
    rig.scanned(ROOT, "startup");
    eventually("a folder is written", || untitled(&rig) < 5).await;
    first.kill();
    // 进程死后，替身还会把这一批剩下的写完。
    tokio::time::sleep(delay * 5).await;
    let written = 5 - untitled(&rig);
    rig.storaged.serve(rig.world.storaged());
    let before = folders(&rig).len();

    rig.world.host().interrupt_tasks();
    let mut second = rig.world.spawn(PROGRAM, 2);
    second.wait_ready().await;
    let task = rig.finished(1).await;
    assert_eq!(task.state, TaskState::Done, "{:?}", task.error);
    assert_eq!(untitled(&rig), 0);
    let again = folders(&rig).len() - before;
    assert_eq!(
        again,
        5 - written,
        "folders already in the database are left alone"
    );
    // 中断前没来得及发的事件要补上，否则封面永远不会下载。
    let mut announced: Vec<_> = rig
        .applied()
        .iter()
        .map(|data| data["movie_ids"][0].as_i64())
        .collect();
    announced.sort_unstable();
    announced.dedup();
    assert_eq!(announced.len(), 5);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_task_stops_writing() {
    let rig = Rig::new(many(60)).await;
    slow_tmdb(&rig, Duration::from_millis(60));
    let _app = rig.app().await;
    rig.scanned(ROOT, "startup");
    eventually("some folders are written", || !folders(&rig).is_empty()).await;
    let id = rig.world.host().tasks()[0].id.clone();
    rig.world.host().cancel_task(&id);
    let task = rig.finished(1).await;
    assert_eq!(task.state, TaskState::Cancelled);
    assert_eq!(task.progress["active_concurrency"], 0);
    let written = folders(&rig).len();
    assert!(written < 60);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(folders(&rig).len(), written);
    assert!(rig.world.storaged().active_leases().is_empty());
}

/// 恢复备份后，旧的影片 ID 和检查点都不能再用；已刮削的数据保留。
#[tokio::test(flavor = "multi_thread")]
async fn a_restored_database_stops_every_task_until_the_next_scan() {
    let rig = Rig::new(many(60)).await;
    slow_tmdb(&rig, Duration::from_millis(60));
    let _app = rig.app().await;
    rig.scanned(ROOT, "startup");
    eventually("some folders are written", || !folders(&rig).is_empty()).await;
    // 排队等着的扫描也基于旧数据库。
    rig.scanned(ROOT, "watcher");
    rig.world
        .host()
        .emit(EventType::DatabaseRestored, "database", json!({}));
    let task = rig.finished(1).await;
    assert_eq!(task.state, TaskState::Cancelled);
    let written = folders(&rig).len();
    assert!(written < 60);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(folders(&rig).len(), written);
    assert_eq!(rig.world.host().tasks().len(), 1);
    assert!(rig.world.storaged().active_leases().is_empty());
    assert_eq!(untitled(&rig), 60 - written, "scraped data stays");
    assert!(rig
        .world
        .storaged()
        .args_of("metadata.clear_scraped")
        .is_empty());

    rig.scanned(ROOT, "startup");
    assert_eq!(rig.finished(2).await.state, TaskState::Done);
    assert_eq!(untitled(&rig), 0);
}

/// 中断的任务还没被接手就恢复了备份：直接取消，不带着旧检查点续跑。
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_while_the_module_is_down_discards_the_checkpoint() {
    let rig = Rig::new(many(60)).await;
    slow_tmdb(&rig, Duration::from_millis(60));
    let mut first = rig.world.spawn(PROGRAM, 1);
    first.wait_ready().await;
    rig.scanned(ROOT, "startup");
    eventually("some folders are written", || !folders(&rig).is_empty()).await;
    first.kill();
    rig.world.host().interrupt_tasks();
    rig.world
        .host()
        .emit(EventType::DatabaseRestored, "database", json!({}));
    let mut second = rig.world.spawn(PROGRAM, 2);
    second.wait_ready().await;
    assert_eq!(rig.finished(1).await.state, TaskState::Cancelled);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rejected_folder_fails_alone() {
    let rig = Rig::new(many(6)).await;
    rig.plugins
        .script(rig.world.host(), "tmdb", |call| Some(exact(call)));
    let storaged = Arc::clone(&rig.storaged);
    rig.world.storaged().on(APPLY, move |args| {
        if args["folder_levels"] == "Show 003" {
            return Err((400, "invalid_arguments".to_owned()));
        }
        let command = storage_api::CommandName::MetadataApplyScraped;
        tokio::task::block_in_place(|| storaged.run(command, args))
    });
    let _app = rig.app().await;
    rig.scanned(ROOT, "startup");
    let task = rig.finished(1).await;
    assert_eq!(task.state, TaskState::Done);
    assert_eq!(
        (&task.result["success"], &task.result["failed"]),
        (&json!(5), &json!(1))
    );
    assert_eq!(untitled(&rig), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn storaged_may_restart_during_a_task() {
    let rig = Rig::new(many(6)).await;
    rig.plugins
        .script(rig.world.host(), "tmdb", |call| Some(exact(call)));
    let _app = rig.app().await;
    rig.world.storaged().set_down(true);
    rig.scanned(ROOT, "startup");
    eventually("the plugin is asked", || rig.plugins.calls().len() == 6).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    rig.world.storaged().set_down(false);
    let task = rig.finished(1).await;
    assert_eq!(task.state, TaskState::Done, "{:?}", task.error);
    assert_eq!(untitled(&rig), 0);
}

/// 两个媒体库同时刮削，同一个库的下一次扫描排队。
#[tokio::test(flavor = "multi_thread")]
async fn libraries_run_side_by_side_and_scans_of_one_library_queue_up() {
    let other = "/media/other";
    let seed =
        many(20)
            .library(other, "tmdb_movie")
            .movie(other, "Show 900", "movie.mkv", &json!({}));
    let rig = Rig::new(seed).await;
    slow_tmdb(&rig, Duration::from_millis(100));
    let _app = rig.app().await;
    rig.scanned(ROOT, "startup");
    rig.scanned(other, "startup");
    eventually("both run", || rig.world.host().tasks().len() == 2).await;
    rig.scanned(ROOT, "watcher");
    rig.scanned(ROOT, "watcher");
    rig.finished(3).await;
    let tasks = rig.world.host().tasks();
    assert_eq!(tasks.len(), 3, "queued scans of one library merge");
    let last = tasks
        .iter()
        .max_by_key(|task| task.created_at.as_str().map(str::to_owned));
    assert_eq!(last.unwrap().result["skipped"], 20);
}

/// 上游故障时任务照常结束，原因是中文，令牌不出现在结果和日志里。
#[tokio::test(flavor = "multi_thread")]
async fn upstream_failures_end_with_a_chinese_reason() {
    const TOKEN: &str = "eyJhbGciOiJIUzI1NiJ9.secret-token";
    let cases: [(&str, TaskState, &str); 5] = [
        (
            "rate-limited",
            TaskState::Done,
            "TMDB 请求过于频繁，已被限流，请稍后再试",
        ),
        (
            "resource-exhausted",
            TaskState::Done,
            "TMDB 插件处理超时或超出内存限额",
        ),
        ("garbage", TaskState::Done, "TMDB 返回的数据无法识别"),
        (
            "upstream",
            TaskState::Done,
            "TMDB：GET https://api.themoviedb.org/3/x?api_key=***",
        ),
        (
            "unauthorized",
            TaskState::Failed,
            "TMDB 拒绝了访问凭据，请检查设置里的令牌是否正确，或清空令牌，只用 Bangumi",
        ),
    ];
    let checks = cases.map(|(code, state, reason)| async move {
        let rig = Rig::new(many(3)).await;
        rig.world
            .host()
            .set_config("tmdb_access_token", json!(TOKEN));
        rig.plugins
            .script(rig.world.host(), "bangumi", |_| Some(nothing()));
        rig.plugins.script(rig.world.host(), "tmdb", move |_| {
            let message = format!("GET https://api.themoviedb.org/3/x?api_key={TOKEN}");
            Some(match code {
                "garbage" => {
                    found(json!({ "fields": ["?"], "exact-match": true, "search-match-passed": 1 }))
                }
                code => fail(code, &message),
            })
        });
        let mut process = rig.world.spawn(PROGRAM, 1);
        process.wait_ready().await;
        rig.scanned(ROOT, "startup");
        let task = rig.finished(1).await;
        assert_eq!(task.state, state, "{code}: {:?}", task.error);
        let told = if state == TaskState::Done {
            task.result["errors"][0]["message"].clone()
        } else {
            task.error.clone()
        };
        assert_eq!(told, reason, "{code}");
        let logs = process.logs();
        assert!(
            logs.contains("a scraper plugin call failed") || code == "garbage",
            "{logs}"
        );
        assert!(!logs.contains(TOKEN), "{code}: the token is in the log");
        assert!(!json!(task.result).to_string().contains(TOKEN));
    });
    futures_util::future::join_all(checks).await;
}

/// 连续 3 部影片连不上 TMDB 之后不再请求它，直接用 Bangumi；过一会儿再试，通了就恢复使用。
#[tokio::test(flavor = "multi_thread")]
async fn an_unreachable_source_is_left_alone_for_a_while() {
    const PAUSE: Duration = Duration::from_secs(2);
    let seed = (0..20).fold(Seed::default().library(ROOT, "auto"), |seed, n| {
        seed.movie(ROOT, &format!("Show {n:03}"), "movie.mkv", &json!({}))
    });
    let rig = Rig::new(seed).await;
    let host = rig.world.host();
    host.set_config("scrape_concurrency_per_library", json!(1));
    // 第 4 部影片改用 Bangumi 时，TMDB 就通了。
    let instead = Arc::new(AtomicUsize::new(0));
    let used = Arc::clone(&instead);
    rig.plugins.script(host, "tmdb", move |call| {
        Some(if used.load(Ordering::SeqCst) < 4 {
            fail("upstream", "timed out")
        } else {
            exact(call)
        })
    });
    rig.plugins.provide(host, "bangumi", move |call| {
        instead.fetch_add(1, Ordering::SeqCst);
        async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            let title = &call["input"]["search_name"];
            let fields = json!({ "title": title, "source-id": "9", "scraper-source": "bangumi" });
            resolved(fields, true, false)
        }
    });
    let build = |platform| Metadata::new(platform).unwrap().with_outage_pause(PAUSE);
    let _app = rig.world.mount(build).await;
    rig.scanned(ROOT, "startup");
    let task = rig.finished(1).await;

    assert_eq!(task.result["success"], 20, "{}", task.result);
    let by_bangumi = rig.plugins.calls_of("bangumi", "resolve").len();
    assert!((5..20).contains(&by_bangumi), "{by_bangumi}");
    let calls = rig.plugins.calls_of("tmdb", "resolve").into_iter();
    let mut asked: Vec<_> = calls
        .map(|call| call["input"]["search_name"].as_str().unwrap().to_owned())
        .collect();
    asked.dedup();
    let folder = |n: usize| format!("Show {n:03}");
    let expected: Vec<_> = (0..3).chain(by_bangumi..20).map(folder).collect();
    assert_eq!(asked, expected);
    let summary = task.result["errors"].as_array().unwrap();
    let told = json!({ "message": "TMDB 无法连接，已改用 Bangumi", "count": by_bangumi - 3 });
    assert!(summary.contains(&told), "{summary:?}");
}

/// 没有插件可用时任务失败并说明，不把每个目录都记成没找到。
#[tokio::test(flavor = "multi_thread")]
async fn a_missing_plugin_fails_the_task() {
    let rig = Rig::new(many(3)).await;
    rig.world.host().withdraw("scraper.tmdb@1");
    let _app = rig.app().await;
    rig.scanned(ROOT, "startup");
    let task = rig.finished(1).await;
    assert_eq!(task.state, TaskState::Failed);
    assert_eq!(task.error, "TMDB 插件没有运行");
}

/// 应用刚启动时插件还在编译，要等它，不能当成来源出错改用别处的结果。
#[tokio::test(flavor = "multi_thread")]
async fn scraping_waits_for_plugins_that_are_still_starting() {
    let rig = Rig::new(many(1)).await;
    let states = PluginHost::start(&rig);
    states.report(Some(("starting", "")));
    let host = rig.world.host();
    rig.plugins.withdraw(host, "tmdb");
    let _app = rig.app().await;
    rig.scanned(ROOT, "startup");
    tokio::time::sleep(Duration::from_secs(7)).await;
    let found = json!({ "title": "剧", "tmdb-id": 7, "scraper-source": "tmdb" });
    rig.plugins
        .script(host, "tmdb", move |call| match call["op"].as_str() {
            Some("resolve") => Some(resolved(found.clone(), true, false)),
            _ => Some(nothing()),
        });
    let task = rig.finished(1).await;
    assert_eq!(task.result["success"], 1, "{}", task.result);
    assert!(rig.plugins.calls_of("bangumi", "resolve").is_empty());
}

/// 换代时旧插件回 503，稍后重试就能找到新的。
#[tokio::test(flavor = "multi_thread")]
async fn a_draining_plugin_is_asked_again() {
    let rig = Rig::new(many(1)).await;
    let asked = Arc::new(AtomicUsize::new(0));
    rig.plugins.script(rig.world.host(), "tmdb", move |call| {
        Some(if asked.fetch_add(1, Ordering::SeqCst) == 0 {
            let status = axum::http::StatusCode::SERVICE_UNAVAILABLE;
            axum::response::IntoResponse::into_response(status)
        } else {
            exact(call)
        })
    });
    let _app = rig.app().await;
    rig.scanned(ROOT, "startup");
    let task = rig.finished(1).await;
    assert_eq!(task.result["success"], 1, "{:?}", task.error);
}
