//! DIFF-119：刮削时来源里还没有的新集，之后每天查一次补上。

mod support;

use std::collections::BTreeMap;
use std::time::Duration;

use axum::response::Response;
use metadata::Metadata;
use sdk::testkit::{eventually, TestApp};
use serde_json::{json, Map, Value};
use support::{delta, fail, found, nothing, Rig, Seed};

const ROOT: &str = "/media/anime";
const NEVER: Duration = Duration::from_secs(3600);

/// 已经匹配到 `series`，还没有标题。
fn untitled(series: i64) -> Value {
    json!({ "title": "剧", "tmdb_id": series, "tmdb_type": "tv", "source_id": series.to_string(),
        "scraper_source": "tmdb", "cast": "[{\"name\": \"全剧演员\"}]", "crew": "[]" })
}

fn with(mut row: Value, more: Value) -> Value {
    let more = more.as_object().unwrap().clone();
    row.as_object_mut().unwrap().extend(more);
    row
}

/// 每部剧有第 1、2 季，每季 `episodes` 集。
fn tmdb(call: &Value, episodes: i64) -> Response {
    let args: Value = serde_json::from_str(call["args_json"].as_str().unwrap_or("{}")).unwrap();
    match (call["op"].as_str().unwrap(), call["kind"].as_str()) {
        ("detail", _) => {
            let id = call["source_id"].as_str().unwrap();
            let seasons = [1, 2].map(|number| json!({ "season_number": number }));
            found(
                json!({ "title": "剧", "source-id": id, "tmdb-id": id.parse::<i64>().unwrap(),
                "tmdb-type": "tv", "scraper-source": "tmdb", "cast": [], "crew": [], "studios": [],
                "scraper-raw": json!({ "seasons": seasons }).to_string() }),
            )
        }
        (_, Some("season")) => {
            let known = args["season_num"].as_i64().unwrap() <= 2;
            let listed = (1..=if known { episodes } else { 0 }).map(|n| {
                let name = format!("S{} 之 {n}", args["season_num"]);
                json!({ "episode_number": n, "name": name, "overview": "本集简介",
                    "still_path": format!("https://x/{n}.jpg") })
            });
            found(json!({ "episodes": listed.collect::<Vec<_>>() }))
        }
        _ => nothing(),
    }
}

async fn rig(seed: Seed, episodes: i64) -> Rig {
    let rig = Rig::new(seed.library(ROOT, "auto")).await;
    let host = rig.world.host();
    host.set_config("tmdb_access_token", json!("a-token"));
    rig.artwork();
    let answer = move |call: &Value| Some(tmdb(call, episodes));
    rig.plugins.script(host, "tmdb", answer);
    rig
}

async fn start(rig: &Rig, interval: Duration) -> TestApp<Metadata> {
    scheduled(rig, Duration::ZERO, interval).await
}

async fn scheduled(rig: &Rig, first: Duration, interval: Duration) -> TestApp<Metadata> {
    let build = |platform| {
        let module = Metadata::new(platform).unwrap();
        module.with_recheck(first, interval)
    };
    rig.world.mount(build).await
}

/// 请求过的季，和有没有绕过缓存。
fn seasons(rig: &Rig) -> Vec<(i64, i64, bool)> {
    let calls = rig.plugins.calls_of("tmdb", "extras").into_iter();
    calls
        .map(|call| {
            assert_eq!(call["kind"], "season", "{call}");
            let args: Value = serde_json::from_str(call["args_json"].as_str().unwrap()).unwrap();
            let bypass = call["ctx"]["bypass_cache"].as_bool().unwrap();
            let number = |name: &str| args[name].as_i64().unwrap();
            (number("series_id"), number("season_num"), bypass)
        })
        .collect()
}

fn titles(rig: &Rig) -> Vec<Value> {
    let movies = rig.movies().into_values();
    movies.map(|movie| movie["episode_title"].clone()).collect()
}

// DIFF-119：没有扫描触发也会查；同一季的几集只请求一次，而且绕过缓存。只补空缺。
#[tokio::test(flavor = "multi_thread")]
async fn a_new_episode_gets_its_title_later() {
    let folder = "剧/Season 1";
    let titled = json!({ "episode_title": "用户写的", "tmdb_season": 1, "tmdb_episode": 1 });
    let written = json!({ "episode_overview": "已有简介", "episode_still_local": "/s/3.jpg" });
    let seed = Seed::default()
        .movie(ROOT, folder, "E01.mkv", &with(untitled(7), titled))
        .movie(ROOT, folder, "E02.mkv", &untitled(7))
        .movie(ROOT, folder, "E03.mkv", &with(untitled(7), written))
        .movie(ROOT, folder, "E04.mkv", &untitled(7));
    let rig = rig(seed, 3).await;
    let before = rig.movies();
    let _app = start(&rig, NEVER).await;
    eventually("the titles", || !rig.applied().is_empty()).await;

    let changes = delta(&before, &rig.movies());
    let expected = json!({
        format!("{ROOT}/{folder}/E02.mkv"): {
            "tmdb_season": 1, "tmdb_episode": 2, "episode_title": "S1 之 2",
            "episode_overview": "本集简介", "episode_still": "https://x/2.jpg",
            "episode_still_local": "/stills/2.jpg",
        },
        format!("{ROOT}/{folder}/E03.mkv"): {
            "tmdb_season": 1, "tmdb_episode": 3, "episode_title": "S1 之 3",
            "episode_still": "https://x/3.jpg",
        },
    });
    let changes: Map<String, Value> = changes
        .into_iter()
        .map(|(path, mut row)| {
            row.remove("updated_at");
            (path, Value::Object(row))
        })
        .collect();
    assert_eq!(Value::Object(changes), expected);
    assert_eq!(seasons(&rig), [(7, 1, true)]);
    let details = rig.plugins.calls_of("tmdb", "detail");
    assert_eq!(details.len(), 1);
    assert_eq!(details[0]["ctx"]["bypass_cache"], true);
    assert_eq!(rig.applied()[0]["cover_remote"], "");
    assert!(rig.world.host().tasks().is_empty());
}

// DIFF-119：到了时间才再查。来源列出了这一集但还没有标题时先补剧照，只写一次；
// 有了标题就补上，之后不再请求。
#[tokio::test(flavor = "multi_thread")]
async fn an_episode_is_asked_for_until_it_appears() {
    let seed = Seed::default().movie(ROOT, "剧", "S01E05.mkv", &untitled(7));
    let rig = rig(seed, 3).await;
    let host = rig.world.host();
    rig.plugins.withdraw(host, "tmdb");
    rig.plugins.script(host, "tmdb", |call| {
        let nameless =
            json!([{ "episode_number": 5, "name": "", "still_path": "https://x/5.jpg" }]);
        Some(match call["kind"].as_str() {
            Some("season") => found(json!({ "episodes": nameless })),
            _ => tmdb(call, 0),
        })
    });
    let app = start(&rig, NEVER).await;
    eventually("the still", || !rig.applied().is_empty()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(seasons(&rig).len(), 1, "not again before the next day");
    let movie = rig.movies().into_values().next().unwrap();
    assert_eq!(movie["episode_still"], "https://x/5.jpg");
    assert_eq!(movie["episode_title"], Value::Null);
    drop(app);

    let _app = start(&rig, Duration::from_millis(100)).await;
    eventually("more checks", || seasons(&rig).len() >= 4).await;
    assert_eq!(rig.applied().len(), 1, "nothing new to write");
    rig.plugins.withdraw(host, "tmdb");
    rig.plugins.script(host, "tmdb", |call| Some(tmdb(call, 5)));
    eventually("the title", || titles(&rig) == ["S1 之 5"]).await;
    let asked = seasons(&rig).len();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(seasons(&rig).len() <= asked + 1, "done with it");
}

// DIFF-119：TMDB 为没有标题的集起的“第 N 集”算没有标题。有了真标题才替换，仍是占位
// 标题时只补剧照。应答是录制的《权力的游戏》第 0 季，第 313 集至今没有标题。
#[tokio::test(flavor = "multi_thread")]
async fn diff_119_a_placeholder_gives_way_to_the_real_title() {
    const RECORDED: &str = "fixtures/media";
    let placeholder = |number: i64| {
        let name = format!("第 {number} 集");
        let episode = json!({ "tmdb_season": 0, "tmdb_episode": number, "episode_title": name });
        with(untitled(1399), episode)
    };
    let drawn = json!({ "episode_still": "https://x/old.jpg", "episode_overview": "旧简介",
        "episode_still_local": "/s/old.jpg" });
    let folder = "剧/Season 0";
    let seed = Seed::default()
        .library(RECORDED, "auto")
        .movie(
            RECORDED,
            folder,
            "S00E312.mkv",
            &with(placeholder(312), drawn),
        )
        .movie(RECORDED, folder, "S00E313.mkv", &placeholder(313))
        .movie(RECORDED, folder, "S00E314.mkv", &placeholder(314));
    let rig = Rig::new(seed).await;
    let host = rig.world.host();
    host.set_config("tmdb_access_token", json!("a-token"));
    rig.artwork();
    rig.plugins.replay(host);
    let before = rig.movies();
    let _app = start(&rig, Duration::from_millis(100)).await;
    eventually("more checks", || seasons(&rig).len() >= 4).await;

    assert_eq!(rig.applied().len(), 1, "a placeholder is not written again");
    let changes = delta(&before, &rig.movies());
    let changed = |number: i64| &changes[&format!("{RECORDED}/{folder}/S00E{number}.mkv")];
    assert_eq!(changes.len(), 2);
    assert!(!changed(313).contains_key("episode_title"));
    assert!(changed(313)["episode_still"].as_str().is_some());
    assert_eq!(changed(314)["episode_title"], "权力的游戏：最后的守夜人");
    assert!(changed(314)["episode_still"].as_str().is_some());
}

// DIFF-119：只管最近 30 天变动过的目录里、已匹配到 TMDB 剧集的正片。
#[tokio::test(flavor = "multi_thread")]
async fn other_movies_are_not_asked_for() {
    let film = json!({ "tmdb_type": "movie" });
    let seed = Seed::default()
        .library("/media/off", "none")
        .insert(
            "library_settings",
            &json!({ "media_root": "/media/disabled", "scraper": "auto", "enabled": 0 }),
        )
        .movie("/media/off", "剧", "E01.mkv", &untitled(1))
        .movie("/media/disabled", "剧", "E01.mkv", &untitled(2))
        .movie(ROOT, "电影", "E01.mkv", &with(untitled(3), film))
        .movie(ROOT, "没有集号", "Trailer.mkv", &untitled(4))
        .movie(
            ROOT,
            "花絮",
            "E01.mkv",
            &with(untitled(5), json!({ "content_role": "special" })),
        )
        .movie(
            ROOT,
            "很久以前",
            "E01.mkv",
            &with(untitled(6), json!({ "created_at": "2020-01-01 00:00:00" })),
        )
        .insert(
            "movies",
            &with(
                untitled(8),
                json!({ "path": format!("{ROOT}/E01.mkv"), "code": "", "folder_levels": ".",
                    "media_root": ROOT }),
            ),
        )
        .movie(ROOT, "没有匹配", "E01.mkv", &json!({ "tmdb_type": "tv" }))
        .movie(ROOT, "要查的", "E01.mkv", &untitled(9));
    let rig = rig(seed, 3).await;
    let _app = start(&rig, NEVER).await;
    eventually("both titles", || seasons(&rig).len() == 2).await;
    // 8 直接放在媒体库根目录，是认得出集号的剧集（DIFF-122）。
    assert_eq!(seasons(&rig), [(8, 1, true), (9, 1, true)]);
    assert_eq!(rig.plugins.calls_of("tmdb", "detail").len(), 2);
}

// DIFF-119：没有令牌或者停用了 TMDB 时不请求；刚启动时也不请求。
#[tokio::test(flavor = "multi_thread")]
async fn sometimes_nothing_is_asked() {
    let disabled = json!({ "name": "tmdb_tv", "version": "1.0.0", "label": "", "enabled": 0,
        "builtin": 1, "entrypoint": "", "class_name": "", "installed_path": "" });
    for (token, first, controls) in [
        ("", Duration::ZERO, None),
        ("a-token", Duration::ZERO, Some(disabled)),
        ("a-token", NEVER, None),
    ] {
        let mut seed = Seed::default().movie(ROOT, "剧", "E01.mkv", &untitled(7));
        if let Some(row) = controls {
            seed = seed.insert("scraper_plugins", &row);
        }
        let rig = rig(seed, 3).await;
        let host = rig.world.host();
        host.set_config("tmdb_access_token", json!(token));
        let _app = scheduled(&rig, first, Duration::from_millis(20)).await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(rig.plugins.calls(), []);
    }
}

// DIFF-119：同一季放在两个目录里，第二次读刚更新的缓存。并进前面一季的沿用原来
// 的偏移；那一季有别的集、只缺这一集时，不当作并季。
#[tokio::test(flavor = "multi_thread")]
async fn several_folders_share_a_season() {
    let merged =
        |episode| json!({ "tmdb_season": 2, "tmdb_episode": episode, "episode_title": "有" });
    let seed = Seed::default()
        .movie(ROOT, "剧/Season 1", "E09.mkv", &untitled(7))
        .movie(ROOT, "剧/Season 1 4K", "E01.mkv", &untitled(7))
        .movie(
            ROOT,
            "剧/Season 2",
            "E01.mkv",
            &with(untitled(7), merged(1)),
        )
        .movie(ROOT, "剧/Season 2", "E02.mkv", &untitled(7))
        .movie(
            ROOT,
            "剧/Season 2",
            "E03.mkv",
            &with(untitled(7), merged(3)),
        )
        .movie(ROOT, "剧/Season 3", "E01.mkv", &untitled(7));
    let rig = rig(seed, 5).await;
    let _app = start(&rig, NEVER).await;
    eventually("the titles", || !rig.applied().is_empty()).await;
    let expected = [
        (7, 1, true),
        (7, 1, false),
        (7, 2, true),
        (7, 3, true),
        (7, 2, false),
    ];
    assert_eq!(seasons(&rig), expected);
    let movies = rig.movies();
    let title = |file: &str| movies[&format!("{ROOT}/剧/{file}")]["episode_title"].clone();
    assert_eq!(title("Season 1/E09.mkv"), Value::Null);
    assert_eq!(title("Season 1 4K/E01.mkv"), "S1 之 1");
    assert_eq!(title("Season 2/E02.mkv"), "S2 之 2");
    assert_eq!(title("Season 3/E01.mkv"), "S2 之 4");
}

// DIFF-119：一部剧出错不影响别的；来源连不上时停下，等下一次。
#[tokio::test(flavor = "multi_thread")]
async fn a_failure_waits_for_the_next_day() {
    for (code, updated) in [("invalid-input", 1), ("unauthorized", 0)] {
        let seed = Seed::default()
            .movie(ROOT, "甲", "E01.mkv", &untitled(1))
            .movie(ROOT, "乙", "E01.mkv", &untitled(2));
        let rig = rig(seed, 3).await;
        rig.plugins.withdraw(rig.world.host(), "tmdb");
        rig.plugins.script(rig.world.host(), "tmdb", move |call| {
            let is_first = call["source_id"] == "1";
            Some(if is_first {
                fail(code, "")
            } else {
                tmdb(call, 3)
            })
        });
        let _app = start(&rig, NEVER).await;
        let done = || rig.applied().len() == updated && !rig.plugins.calls().is_empty();
        eventually("the check", done).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let asked = rig.plugins.calls_of("tmdb", "detail").len();
        assert_eq!(
            (rig.applied().len(), asked),
            (updated, 1 + updated),
            "{code}"
        );
    }
}

// DIFF-119：查询期间用户改匹配到别的剧，以用户的为准。
#[tokio::test(flavor = "multi_thread")]
async fn a_choice_made_meanwhile_is_kept() {
    let seed = Seed::default().movie(ROOT, "剧", "E01.mkv", &untitled(7));
    let rig = rig(seed, 3).await;
    let host = rig.world.host();
    rig.plugins.withdraw(host, "tmdb");
    rig.plugins.provide(host, "tmdb", |call| async move {
        if call["op"] == "extras" {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        tmdb(&call, 3)
    });
    let _app = start(&rig, NEVER).await;
    eventually("the question", || !seasons(&rig).is_empty()).await;
    rig.edit("UPDATE movies SET tmdb_id=8, source_id='8'");
    let before = rig.movies();
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert_eq!(delta(&before, &rig.movies()), BTreeMap::new());
}
