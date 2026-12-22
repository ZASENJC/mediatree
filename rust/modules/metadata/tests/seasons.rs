//! 并季：TMDB 把本地的几季合成一季时，按前面各季已匹配的集数推算偏移。
//!
//! 期望值由 `fixtures/season_merge.py` 运行 Python 后端得到。

mod support;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sdk::testkit::eventually;
use sdk::TaskState;
use serde_json::{json, Value};
use support::{fail, found, nothing, resolved, Rig, Seed};

const ROOT: &str = "/media/tv";
const PROGRAM: &str = env!("CARGO_BIN_EXE_mod-metadata");

/// DIFF-107 改变的全部结果：场景、文件、现在的集号。Python 按文件数算偏移，缺集和重复的版本
/// 会让后面的季错位。
const LONGEST_EPISODE_COUNTS: [(&str, &str, i64); 6] = [
    ("前一季缺集", "剧/Season 2/S02E01.mkv", 4),
    ("前一季缺集", "剧/Season 2/S02E02.mkv", 5),
    ("并进来的季缺集", "剧/Season 3/S03E01.mkv", 5),
    ("同一集有两个版本", "剧/Season 2/S02E01.1080p.mkv", 3),
    ("同一集有两个版本", "剧/Season 2/S02E01.2160p.mkv", 3),
    ("同一集有两个版本", "剧/Season 3/S03E01.mkv", 4),
];

fn scenarios() -> Vec<Value> {
    serde_json::from_str(include_str!("fixtures/season_merge.json")).unwrap()
}

/// 哪一季的请求出错、错误码是什么。`stalled` 表示一直不回答。
type Fault = Arc<Mutex<Option<(i64, &'static str)>>>;

/// TMDB 的回答与 `season_merge.py` 里的相同。
async fn library(scenario: &Value, fault: Fault) -> Rig {
    let mut seed = Seed::default().library(ROOT, "tmdb_tv");
    for movie in scenario["movies"].as_array().unwrap() {
        let extra = match movie.get("tmdb_episode") {
            Some(episode) => json!({ "title": "剧", "cover_remote": "u", "tmdb_id": 7,
                "tmdb_type": "tv", "tmdb_season": movie["tmdb_season"], "tmdb_episode": episode }),
            None => json!({}),
        };
        let text = |key: &str| movie[key].as_str().unwrap();
        seed = seed.movie(ROOT, text("folder"), text("file"), &extra);
    }
    let rig = Rig::new(seed).await;
    rig.artwork();
    let seasons = scenario["tmdb"].clone();
    rig.plugins.script(rig.world.host(), "tmdb", move |call| {
        let args = call["args_json"].as_str().unwrap_or("{}");
        let args: Value = serde_json::from_str(args).unwrap();
        let season = args["season_num"].to_string();
        let broken = |(number, _): &(i64, &str)| {
            call["kind"] == "season" && args["season_num"] == *number
        };
        let fault = || fault.lock().unwrap().filter(broken);
        while fault().is_some_and(|(_, code)| code == "stalled") {
            tokio::task::block_in_place(|| std::thread::sleep(Duration::from_millis(20)));
        }
        if let Some((_, code)) = fault() {
            return Some(fail(code, "HTTP 错误"));
        }
        Some(match call["kind"].as_str() {
            None => {
                let numbers = seasons.as_object().unwrap().keys();
                let numbers: Vec<_> = numbers
                    .map(|number| json!({ "season_number": number.parse::<i64>().unwrap() }))
                    .collect();
                resolved(
                    json!({ "title": "剧", "tmdb-id": 7, "tmdb-type": "tv", "source-id": "7",
                        "scraper-source": "tmdb", "cover-remote": "https://image.tmdb.org/show.jpg",
                        "cast": [{ "name": "全剧演员" }],
                        "scraper-raw": json!({ "seasons": numbers }).to_string() }),
                    true,
                    false,
                )
            }
            Some("episode") => {
                let name = format!("第 {} 集演员", args["ep_num"]);
                found(json!({ "cast": [{ "name": name }], "crew": [] }))
            }
            Some("season") => match seasons[&season].as_array() {
                Some(episodes) => {
                    let episodes = episodes.iter().map(|n| {
                        let still = format!("https://image.tmdb.org/{season}-{n}.jpg");
                        json!({ "episode_number": n, "name": format!("第 {n} 集"), "still_path": still })
                    });
                    found(json!({ "episodes": episodes.collect::<Vec<_>>() }))
                }
                None => nothing(),
            },
            Some(other) => panic!("{other}"),
        })
    });
    rig
}

async fn scrape(scenario: &Value) -> Rig {
    let rig = library(scenario, Arc::default()).await;
    let _app = rig.app().await;
    rig.scanned(ROOT, "startup");
    rig.finished(1).await;
    rig
}

fn actors(cast: &Value) -> Vec<Value> {
    let cast: Value = serde_json::from_str(cast.as_str().unwrap_or("[]")).unwrap();
    let people = cast.as_array().unwrap().iter();
    people.map(|person| person["name"].clone()).collect()
}

// DIFF-107：前面各季的长度取最大集号。除了列出的这些，结果与 Python 完全相同。
#[tokio::test(flavor = "multi_thread")]
async fn merged_seasons_match_python() {
    let mut unused: BTreeSet<_> = LONGEST_EPISODE_COUNTS.into_iter().collect();
    for scenario in scenarios() {
        let movies = scrape(&scenario).await.movies();
        for (file, expected) in scenario["expected"].as_object().unwrap() {
            let mut expected = expected.clone();
            let changed = LONGEST_EPISODE_COUNTS
                .into_iter()
                .find(|(name, path, _)| scenario["name"] == *name && file == path);
            if let Some(change) = changed {
                assert_ne!(expected["tmdb_episode"], change.2, "{change:?}");
                expected["tmdb_episode"] = json!(change.2);
                expected["episode_title"] = json!(format!("第 {} 集", change.2));
                expected["episode_still"] =
                    json!(format!("https://image.tmdb.org/1-{}.jpg", change.2));
                expected["episode_still_local"] = json!(format!("/stills/1-{}.jpg", change.2));
                unused.remove(&change);
            }
            let actual = &movies[&format!("{ROOT}/{file}")];
            for (column, expected) in expected.as_object().unwrap() {
                let label = format!("{} {file} {column}", scenario["name"]);
                if column == "cast" {
                    assert_eq!(actors(&actual[column]), actors(expected), "{label}");
                } else {
                    assert_eq!(actual[column], *expected, "{label}");
                }
            }
        }
    }
    assert!(unused.is_empty(), "{unused:?}");
}

/// 各季匹配到的集号，没有写入的是 `null`。
fn matched(rig: &Rig) -> Value {
    let movies = rig.movies().into_values();
    movies
        .map(|movie| json!([movie["title"], movie["tmdb_season"], movie["tmdb_episode"]]))
        .collect()
}

// DIFF-108：TMDB 限流或出错不代表没有这一季。不合并、不写库，恢复后的下一次刮削补上。
#[tokio::test(flavor = "multi_thread")]
async fn an_upstream_error_never_merges_a_season() {
    let new = |season: i64| json!({ "folder": format!("剧/Season {season}"), "file": "E01.mkv" });
    let blank = json!([null, null, null]);
    // TMDB 上有哪些季、哪一季出错、出错时和恢复后各季的结果。
    let cases = [
        // 查这一季时出错：不能并进第 1 季。
        (
            json!({ "1": [1, 2, 3], "2": [1] }),
            2,
            json!([["剧", 1, 1], blank]),
            json!([["剧", 1, 1], ["剧", 2, 1]]),
        ),
        // 前面的季出错：算不出偏移，后面要合并的季也不写。
        (
            json!({ "1": [1, 2, 3] }),
            1,
            json!([blank, blank]),
            json!([["剧", 1, 1], ["剧", 1, 2]]),
        ),
    ];
    for code in ["rate-limited", "upstream"] {
        for (tmdb, broken, during, after) in &cases {
            let fault = Fault::new(Mutex::new(Some((*broken, code))));
            let scenario = json!({ "tmdb": tmdb, "movies": [new(1), new(2)] });
            let rig = library(&scenario, Arc::clone(&fault)).await;
            let _app = rig.app().await;
            rig.scanned(ROOT, "startup");
            let task = rig.finished(1).await;
            assert_eq!(matched(&rig), *during, "{code} {broken}");
            assert_eq!(task.state, TaskState::Done);
            let failed = during.as_array().unwrap().iter();
            let failed = failed.filter(|row| **row == blank).count();
            assert_eq!(task.result["failed"], failed, "{}", task.result);
            let reason = task.result["errors"][0]["message"].as_str().unwrap();
            assert!(reason.starts_with("TMDB "), "{reason}");
            assert!(rig
                .applied()
                .iter()
                .all(|event| event["movie_ids"] == json!([1])));

            fault.lock().unwrap().take();
            rig.scanned(ROOT, "watcher");
            let task = rig.finished(2).await;
            assert_eq!(matched(&rig), *after, "{code} {broken}");
            assert_eq!(task.result["success"], failed, "{}", task.result);
        }
    }
}

// DIFF-108：合并时查目标季出错，这一季和它后面的季都留给下一次。
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_merge_is_retried_in_order() {
    let stored = |episode: i64| {
        json!({ "folder": "剧/Season 1", "file": format!("E0{episode}.mkv"),
            "tmdb_season": 1, "tmdb_episode": episode })
    };
    let new = |season: i64| json!({ "folder": format!("剧/Season {season}"), "file": "E01.mkv" });
    let scenario = json!({
        "tmdb": { "1": [1, 2, 3, 4] },
        "movies": [stored(1), stored(2), new(2), new(3)],
    });
    let fault = Fault::new(Mutex::new(Some((1, "rate-limited"))));
    let rig = library(&scenario, Arc::clone(&fault)).await;
    let _app = rig.app().await;
    rig.scanned(ROOT, "startup");
    let task = rig.finished(1).await;
    let blank = json!([null, null, null]);
    assert_eq!(
        matched(&rig),
        json!([["剧", 1, 1], ["剧", 1, 2], blank, blank])
    );
    assert_eq!(task.result["failed"], 2, "{}", task.result);

    fault.lock().unwrap().take();
    rig.scanned(ROOT, "watcher");
    rig.finished(2).await;
    let expected = json!([["剧", 1, 1], ["剧", 1, 2], ["剧", 1, 3], ["剧", 1, 4]]);
    assert_eq!(matched(&rig), expected);
}

/// 等着合并的季在进程被杀之后重新刮削，已经写好的不动。
#[tokio::test(flavor = "multi_thread")]
async fn a_killed_process_resumes_its_merges() {
    let new = |season: i64| json!({ "folder": format!("剧/Season {season}"), "file": "E01.mkv" });
    let scenario = json!({
        "tmdb": { "1": [1, 2, 3, 4], "3": [1] },
        "movies": [
            { "folder": "剧/Season 1", "file": "E01.mkv", "tmdb_season": 1, "tmdb_episode": 1 },
            new(2), new(3), new(4),
        ],
    });
    let fault = Fault::new(Mutex::new(Some((1, "stalled"))));
    let rig = library(&scenario, Arc::clone(&fault)).await;
    let mut first = rig.world.spawn(PROGRAM, 1);
    first.wait_ready().await;
    rig.scanned(ROOT, "startup");
    let writes = || rig.world.storaged().args_of("metadata.apply_scraped").len();
    let asked = || {
        let calls = rig.plugins.calls_of("tmdb", "extras").into_iter();
        let wanted = |call: &Value| call["args_json"].as_str().unwrap().contains(r#"_num":1"#);
        calls.filter(wanted).count()
    };
    eventually("the merge has started", || asked() == 1 && writes() == 1).await;
    first.kill();
    fault.lock().unwrap().take();

    rig.world.host().interrupt_tasks();
    let mut second = rig.world.spawn(PROGRAM, 2);
    second.wait_ready().await;
    let task = rig.finished(1).await;
    assert_eq!(task.state, TaskState::Done, "{:?}", task.error);
    let expected = json!([["剧", 1, 1], ["剧", 1, 2], ["剧", 3, 1], ["剧", 1, 4]]);
    assert_eq!(matched(&rig), expected);
    assert_eq!(task.result["success"], 3, "{}", task.result);
    assert_eq!(task.result["total"], 4, "{}", task.result);
    assert_eq!(writes(), 3, "no folder is written twice");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_season_tmdb_knows_is_never_merged() {
    let scenarios = scenarios();
    let known = scenarios
        .iter()
        .filter(|scenario| !scenario["tmdb"]["2"].is_null() && scenario["tmdb"]["3"].is_null());
    let mut checked = 0;
    for scenario in known {
        let rig = scrape(scenario).await;
        let calls = rig.plugins.calls_of("tmdb", "extras").into_iter();
        let mut seasons: Vec<_> = calls
            .filter(|call| call["kind"] == "season")
            .map(|call| call["args_json"].as_str().unwrap().to_owned())
            .collect();
        seasons.sort();
        // 每个目录只查自己的那一季。合并会再查一次第 1 季。
        assert_eq!(seasons.len(), 2, "{} {seasons:?}", scenario["name"]);
        assert!(seasons[0].contains(r#""season_num":1"#), "{seasons:?}");
        assert!(seasons[1].contains(r#""season_num":2"#), "{seasons:?}");
        checked += 1;
    }
    assert_eq!(checked, 2);
}
