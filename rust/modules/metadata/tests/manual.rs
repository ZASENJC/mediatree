//! 用户点的单次操作：写入范围、失败时保留原来的内容、给用户看的原因。

mod support;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::Request;
use axum::response::Response;
use sdk::testkit::{eventually, TestApp};
use serde_json::{json, Map, Value};
use support::{delta, fail, found, golden, nothing, resolved, Movies, Rig, Seed};

type App = TestApp<metadata::Metadata>;

const ROOT: &str = "/media/library";
const OTHER: &str = "/media/other";

/// 每部剧有第 0、1、2 季，每季三集；电影的编号是 8。
fn tmdb(call: &Value) -> Option<Response> {
    let show = || {
        let seasons = [0, 1, 2].map(|number| json!({ "season_number": number }));
        json!({ "title": "剧", "overview": "新简介", "tmdb-id": 7, "tmdb-type": "tv",
            "source-id": "7", "scraper-source": "tmdb", "cover-remote": "https://x/show.jpg",
            "backdrop-url": "https://x/wide.jpg", "cast": [{ "name": "全剧演员" }],
            "scraper-raw": json!({ "seasons": seasons }).to_string() })
    };
    let film = || {
        json!({ "title": "电影", "tmdb-id": 8, "tmdb-type": "movie", "source-id": "8",
            "scraper-source": "tmdb", "cover-remote": "https://x/film.jpg" })
    };
    let is_tv = call["ctx"]["scraper_name"] == "tmdb_tv";
    let args = call["args_json"].as_str().unwrap_or("{}");
    let args: Value = serde_json::from_str(args).unwrap();
    Some(
        match (call["op"].as_str().unwrap(), call["kind"].as_str()) {
            ("resolve", _) => resolved(if is_tv { show() } else { film() }, true, false),
            ("detail", _) => {
                let mut fields = if is_tv { show() } else { film() };
                for list in ["cast", "crew", "studios"] {
                    if fields.get(list).is_none() {
                        fields[list] = json!([]);
                    }
                }
                found(fields)
            }
            (_, Some("season")) => {
                let episodes = [1, 2, 3].map(|number| {
                    let name = format!("S{} 第 {number} 集", args["season_num"]);
                    json!({ "episode_number": number, "name": name })
                });
                let known = args["season_num"].as_i64().unwrap() <= 2;
                found(json!({ "episodes": if known { json!(episodes) } else { json!([]) } }))
            }
            _ => nothing(),
        },
    )
}

fn library(scraper: &str) -> Seed {
    Seed::default()
        .library(ROOT, scraper)
        .library(OTHER, scraper)
}

/// 以前匹配到别处的影片。
fn old(title: &str) -> Value {
    json!({ "title": title, "overview": "旧简介", "genre": "旧类型", "tagline": "旧标语",
        "cover_remote": "https://x/old.jpg", "cover_local": "old-key", "tmdb_id": 1,
        "tmdb_type": "tv", "tmdb_season": 9, "tmdb_episode": 9, "episode_title": "旧集名",
        "scraper_source": "tmdb", "source_id": "1", "cast": "[{\"name\": \"旧演员\"}]" })
}

async fn rig(seed: Seed) -> Rig {
    let rig = Rig::new(seed).await;
    rig.plugins.script(rig.world.host(), "tmdb", tmdb);
    rig
}

fn row<'a>(movies: &'a Movies, path: &str) -> &'a Map<String, Value> {
    &movies[&format!("{ROOT}/{path}")]
}

fn id(rig: &Rig, path: &str) -> i64 {
    row(&rig.movies(), path)["id"].as_i64().unwrap()
}

/// 改变了的影片，去掉媒体库前缀。
fn changed(before: &Movies, rig: &Rig) -> Vec<String> {
    let delta = delta(before, &rig.movies());
    let short = |path: &String| path.trim_start_matches(&format!("{ROOT}/")).to_owned();
    delta.keys().map(short).collect()
}

/// 发给 storaged 的元数据写命令。
fn commands(rig: &Rig) -> Vec<String> {
    let commands = rig.world.storaged().commands().into_iter();
    commands
        .map(|command| command.name)
        .filter(|name| name.starts_with("metadata."))
        .collect()
}

async fn rescrape(app: &App, id: i64) -> (u16, Value) {
    let uri = format!("/api/movies/{id}/rescrape");
    let reply = app.post(&uri, Value::Null).await;
    (reply.status.as_u16(), reply.json())
}

async fn choose(app: &App, id: i64, body: Value) -> (u16, Value) {
    let uri = format!("/api/movies/{id}/manual-scrape");
    let reply = app.post(&uri, body).await;
    (reply.status.as_u16(), reply.json())
}

/// 目录操作，`path` 是接口名。
async fn on_folder(app: &App, path: &str, folder: &str, extra: Value) -> (u16, Value) {
    let mut body = json!({ "folder": folder, "media_root": ROOT });
    for (key, value) in extra.as_object().unwrap() {
        body[key] = value.clone();
    }
    let reply = app.post(&format!("/api/{path}"), body).await;
    (reply.status.as_u16(), reply.json())
}

fn detail(answer: &(u16, Value)) -> &str {
    assert_eq!(answer.0, 400, "{answer:?}");
    answer.1["detail"].as_str().unwrap()
}

// DIFF-072、DIFF-087：选中一集时只写这一集，同目录的其他集、子目录和特殊集都不动。
#[tokio::test(flavor = "multi_thread")]
async fn one_episode_is_written_alone() {
    let seed = library("tmdb_tv")
        .movie(ROOT, "剧/Season 1", "S01E01.mkv", &old("第一集"))
        .movie(ROOT, "剧/Season 1", "S01E02.mkv", &old("第二集"))
        .movie(ROOT, "剧/Season 1/加长版", "S01E02.mkv", &old("加长"))
        .movie(ROOT, "剧/Season 2", "S02E02.mkv", &old("另一季"))
        .movie(OTHER, "剧/Season 1", "S01E02.mkv", &old("另一个库"));
    for by_id in [false, true] {
        let rig = rig(seed.clone()).await;
        let app = rig.app().await;
        let before = rig.movies();
        let selected = id(&rig, "剧/Season 1/S01E02.mkv");
        let answer = if by_id {
            choose(
                &app,
                selected,
                json!({ "scraper": "tmdb_tv", "source_id": 7 }),
            )
            .await
        } else {
            rescrape(&app, selected).await
        };
        let mut expected = json!({ "ok": true, "source": "tmdb_tv", "title": "剧" });
        if !by_id {
            expected["affected"] = json!(1);
        }
        assert_eq!(answer, (200, expected));
        assert_eq!(changed(&before, &rig), ["剧/Season 1/S01E02.mkv"]);
        let movies = rig.movies();
        let movie = row(&movies, "剧/Season 1/S01E02.mkv");
        assert_eq!(movie["tmdb_season"], 1);
        assert_eq!(movie["episode_title"], "S1 第 2 集");
        assert_eq!(movie["genre"], Value::Null, "旧的资料整体换掉");
        assert_eq!(commands(&rig), ["metadata.apply_movie"]);
        assert_eq!(
            rig.applied(),
            [json!({ "media_root": ROOT, "movie_ids": [selected],
                "cover_remote": "https://x/show.jpg", "replace": true })]
        );
        let calls = rig.plugins.calls();
        assert!(calls
            .iter()
            .all(|(_, call)| call["ctx"]["bypass_cache"] == true));
    }
}

// DIFF-078：重新精确匹配成功的影片不再待确认；没有成功的、同目录其他的都保持原样。
#[tokio::test(flavor = "multi_thread")]
async fn an_exact_match_leaves_the_review_queue() {
    let mut waiting = old("待确认");
    waiting["pending_review"] = json!(1);
    waiting["review_candidates"] = json!("{\"old\": true}");
    let seed = library("tmdb_movie")
        .movie(ROOT, "片", "a.mkv", &waiting)
        .movie(ROOT, "片", "b.mkv", &waiting);
    let review = |rig: &Rig, file: &str| {
        let movies = rig.movies();
        let movie = row(&movies, file).clone();
        (
            movie["pending_review"].clone(),
            movie["review_candidates"].clone(),
        )
    };
    let old = (json!(1), json!("{\"old\": true}"));

    let rig = rig(seed).await;
    let app = rig.app().await;
    let (a, b) = (id(&rig, "片/a.mkv"), id(&rig, "片/b.mkv"));
    assert_eq!(rescrape(&app, a).await.0, 200);
    assert_eq!(review(&rig, "片/a.mkv"), (json!(0), Value::Null));
    assert_eq!(review(&rig, "片/b.mkv"), old);

    let host = rig.world.host();
    rig.plugins.script(host, "tmdb", |_| Some(nothing()));
    rig.plugins.script(host, "bangumi", |_| Some(nothing()));
    assert_eq!(
        detail(&rescrape(&app, b).await),
        "All scrapers failed: tmdb_movie: no result"
    );
    assert_eq!(review(&rig, "片/b.mkv"), old);

    let unlike = json!({ "title": "完全不同", "source-id": "9", "scraper-source": "tmdb" });
    let answer = move |_: &Value| Some(resolved(unlike.clone(), false, true));
    rig.plugins.script(host, "tmdb", answer);
    assert_eq!(rescrape(&app, b).await.0, 200);
    let (pending, candidates) = review(&rig, "片/b.mkv");
    assert_eq!(pending, 1);
    let candidates: Value = serde_json::from_str(candidates.as_str().unwrap()).unwrap();
    assert_eq!(candidates["matched_title"], "完全不同");
    assert_eq!(review(&rig, "片/a.mkv"), (json!(0), Value::Null));
}

// DIFF-079：不知道属于哪个媒体库的旧记录，只提示，不请求也不写。
#[tokio::test(flavor = "multi_thread")]
async fn a_movie_without_a_library_is_refused() {
    for media_root in [json!(""), Value::Null] {
        let seed = library("tmdb_movie")
            .movie(ROOT, "片", "a.mkv", &json!({ "media_root": media_root }))
            .movie(ROOT, "片", "b.mkv", &old("同名目录"));
        let rig = rig(seed).await;
        let app = rig.app().await;
        let before = rig.movies();
        let selected = id(&rig, "片/a.mkv");
        let answers = [
            rescrape(&app, selected).await,
            choose(
                &app,
                selected,
                json!({ "scraper": "tmdb_movie", "source_id": "8" }),
            )
            .await,
            choose(&app, selected, json!({ "query": "电影" })).await,
        ];
        for answer in &answers {
            assert_eq!(detail(answer), "这部影片没有归属的媒体库，请重新扫描后再试");
        }
        assert_eq!(changed(&before, &rig), Vec::<String>::new());
        assert_eq!(rig.plugins.calls(), []);
        assert_eq!(rig.applied(), Vec::<Value>::new());
        assert!(rig.world.storaged().commands().is_empty());
    }
}

// DIFF-083：目录的手动搜索和应用候选也匹配第 0 季，特殊集保留原样。
#[tokio::test(flavor = "multi_thread")]
async fn season_zero_gets_its_episodes() {
    for route in ["rescrape-folder-manual", "apply-folder-scrape"] {
        let mut special = old("特殊集");
        special["content_role"] = json!("special");
        let seed = library("tmdb_tv")
            .movie(ROOT, "剧/Season 0", "S00E02.mkv", &old("有集号"))
            .movie(ROOT, "剧/Season 0", "花絮.mkv", &old("没有集号"))
            .movie(ROOT, "剧/Season 0/sp", "S00E03.mkv", &special)
            .movie(ROOT, "剧/Season 1", "S01E02.mkv", &old("其他季"));
        let rig = rig(seed).await;
        let app = rig.app().await;
        let before = rig.movies();
        let extra = json!({ "query": "剧", "scraper": "tmdb_tv", "source_id": "7",
            "source": "tmdb", "media_type": "tv" });
        let answer = on_folder(&app, route, "剧/Season 0", extra).await;
        assert_eq!(answer.0, 200, "{answer:?}");
        let expected = ["剧/Season 0/S00E02.mkv", "剧/Season 0/花絮.mkv"];
        assert_eq!(changed(&before, &rig), expected);
        let movies = rig.movies();
        let numbered = row(&movies, expected[0]);
        assert_eq!(numbered["tmdb_season"], 0);
        assert_eq!(numbered["episode_title"], "S0 第 2 集");
        assert_eq!(row(&movies, expected[1])["episode_title"], Value::Null);
    }
}

// DIFF-084：只剩特殊集的目录也算没有影片，旁边的季不受影响。
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_of_specials_has_nothing_to_write() {
    let seed = library("tmdb_tv")
        .movie(
            ROOT,
            "剧/sp",
            "e.mkv",
            &json!({ "content_role": "special" }),
        )
        .movie(ROOT, "剧/Season 1", "S01E01.mkv", &old("旁边"));
    let rig = rig(seed).await;
    let app = rig.app().await;
    let before = rig.movies();
    let extra = json!({ "query": "剧", "source_id": "7", "media_type": "tv" });
    for route in [
        "rescrape-folder",
        "rescrape-folder-manual",
        "apply-folder-scrape",
    ] {
        let answer = on_folder(&app, route, "剧/sp", extra.clone()).await;
        assert_eq!(detail(&answer), "No movies found in folder", "{route}");
    }
    assert_eq!(rig.plugins.calls(), []);
    assert_eq!(changed(&before, &rig), Vec::<String>::new());
}

// DIFF-085：目录名里的 `_` 和 `%` 只是普通字符，名字相似的目录不受影响。
#[tokio::test(flavor = "multi_thread")]
async fn wildcards_in_a_folder_name_are_literal() {
    let seed = library("tmdb_movie")
        .movie(ROOT, "Season_1/甲", "a.mkv", &old("选中"))
        .movie(ROOT, "Season_1/乙", "a.mkv", &old("选中"))
        .movie(ROOT, "Season 1/甲", "a.mkv", &old("相似"))
        .movie(ROOT, "Season_1x/甲", "a.mkv", &old("前缀"))
        .movie(ROOT, "season_1/甲", "a.mkv", &old("大小写"))
        .movie(OTHER, "Season_1/甲", "a.mkv", &old("另一个库"));
    for (route, count) in [
        ("rescrape-folder", "rescraped"),
        ("rescrape-folder-manual", ""),
        ("apply-folder-scrape", "affected"),
    ] {
        let rig = rig(seed.clone()).await;
        let app = rig.app().await;
        let before = rig.movies();
        let extra = json!({ "query": "电影", "source_id": "8" });
        let (status, answer) = on_folder(&app, route, "Season_1", extra).await;
        assert_eq!(status, 200, "{answer}");
        assert_eq!(
            changed(&before, &rig),
            ["Season_1/乙/a.mkv", "Season_1/甲/a.mkv"]
        );
        if !count.is_empty() {
            assert_eq!(answer[count], 2, "{route}");
        }
    }
}

// DIFF-075：照抄给其他子目录时，没有照抄的列保留原值，演职员只编码一次。
#[tokio::test(flavor = "multi_thread")]
async fn sibling_folders_keep_what_is_not_copied() {
    let seed = library("tmdb_tv")
        .movie(ROOT, "剧/Season 1", "S01E01.mkv", &old("甲"))
        .movie(ROOT, "剧/Season 2", "S02E03.mkv", &old("乙"))
        .movie(ROOT, "剧/Season 2", "花絮.mkv", &old("丙"));
    let rig = rig(seed).await;
    let app = rig.app().await;
    let (_, answer) = on_folder(&app, "rescrape-folder", "剧", json!({})).await;
    let expected =
        json!({ "ok": true, "rescraped": 3, "total": 3, "source": "tmdb_tv", "title": "剧" });
    assert_eq!(answer, expected);
    let movies = rig.movies();
    let (first, matched, unnumbered) = (
        row(&movies, "剧/Season 1/S01E01.mkv"),
        row(&movies, "剧/Season 2/S02E03.mkv"),
        row(&movies, "剧/Season 2/花絮.mkv"),
    );
    for copy in [matched, unnumbered] {
        for column in [
            "title",
            "overview",
            "cast",
            "crew",
            "fanart_local",
            "source_id",
        ] {
            assert_eq!(copy[column], first[column], "{column}");
        }
        assert_eq!(copy["genre"], "旧类型");
        assert_eq!(copy["tagline"], "旧标语");
        assert_eq!(copy["cover_remote"], "https://x/show.jpg");
        assert_eq!(copy["cover_local"], Value::Null);
    }
    assert_eq!(first["genre"], Value::Null);
    assert!(first["cast"]
        .as_str()
        .unwrap()
        .starts_with("[{\"name\": \"全剧演员\""));
    assert_eq!(matched["episode_title"], "S2 第 3 集");
    assert_eq!(unnumbered["episode_title"], "旧集名");
}

// DIFF-086：某一季没有取到分集资料时，那一季保留原样，完成数里不算它。
#[tokio::test(flavor = "multi_thread")]
async fn a_season_that_fails_is_not_counted() {
    let seed = library("tmdb_tv")
        .movie(ROOT, "剧/Season 1", "S01E01.mkv", &old("甲"))
        .movie(ROOT, "剧/Season 2", "S02E01.mkv", &old("乙"));
    let rig = rig(seed).await;
    rig.plugins.script(rig.world.host(), "tmdb", |call| {
        let second = call["args_json"]
            .as_str()
            .is_some_and(|args| args.contains("\"season_num\":2"));
        if second {
            Some(fail("trapped", ""))
        } else {
            tmdb(call)
        }
    });
    let app = rig.app().await;
    let before = rig.movies();
    let (status, answer) = on_folder(&app, "rescrape-folder", "剧", json!({})).await;
    assert_eq!(status, 200);
    assert_eq!(
        (&answer["rescraped"], &answer["total"]),
        (&json!(1), &json!(2))
    );
    assert_eq!(changed(&before, &rig), ["剧/Season 1/S01E01.mkv"]);
}

// DIFF-107：并季时先写前面的季，再按它们的最大集号接着排。
#[tokio::test(flavor = "multi_thread")]
async fn a_merged_season_waits_for_the_earlier_ones() {
    // 按名字排序时，Season 10 在 Season 2 前面。
    let seed = library("tmdb_tv")
        .movie(ROOT, "剧/Season 2", "S02E01.mkv", &old("甲"))
        .movie(ROOT, "剧/Season 3", "S03E01.mkv", &old("乙"))
        .movie(ROOT, "剧/Season 10", "S10E01.mkv", &old("丙"));
    let rig = rig(seed).await;
    rig.plugins.script(rig.world.host(), "tmdb", |call| {
        let args = call["args_json"].as_str().unwrap_or("");
        let is_known = !["\"season_num\":3", "\"season_num\":10"]
            .iter()
            .any(|season| args.contains(season));
        if is_known {
            tmdb(call)
        } else {
            Some(nothing())
        }
    });
    let app = rig.app().await;
    let (_, answer) = on_folder(&app, "rescrape-folder", "剧", json!({})).await;
    assert_eq!(answer["rescraped"], 3, "{answer}");
    let movies = rig.movies();
    for (path, episode) in [("Season 3/S03E01", 2), ("Season 10/S10E01", 3)] {
        let merged = row(&movies, &format!("剧/{path}.mkv"));
        assert_eq!(merged["tmdb_season"], 2, "{path}");
        assert_eq!(merged["episode_title"], format!("S2 第 {episode} 集"));
    }
}

// DIFF-108：指定了编号而来源出错时，手动搜索也不改用别的来源，并把原因告诉用户。
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_lookup_says_why_and_changes_nothing() {
    let folder = "片 [tmdbid=8]";
    let seed = library("none").movie(ROOT, folder, "a.mkv", &json!({}));
    let rig = rig(seed).await;
    let host = rig.world.host();
    rig.plugins
        .script(host, "tmdb", |_| Some(fail("trapped", "")));
    rig.plugins.script(host, "bangumi", |_| {
        Some(resolved(json!({ "title": "另一部" }), true, false))
    });
    let app = rig.app().await;
    let before = rig.movies();
    let selected = id(&rig, &format!("{folder}/a.mkv"));
    let query = json!({ "query": folder });
    let by_id = json!({ "scraper": "tmdb_movie", "source_id": "8" });
    let all = "All scrapers failed: TMDB 插件运行出错";
    assert_eq!(detail(&choose(&app, selected, query.clone()).await), all);
    let manual = on_folder(&app, "rescrape-folder-manual", folder, query).await;
    assert_eq!(detail(&manual), all);
    assert_eq!(
        detail(&choose(&app, selected, by_id).await),
        "Failed to fetch detail from tmdb_movie: TMDB 插件运行出错"
    );
    assert_eq!(
        rig.plugins.calls_of("bangumi", "resolve"),
        Vec::<Value>::new()
    );
    assert_eq!(changed(&before, &rig), Vec::<String>::new());

    // 来源正常但没有结果时，照常换下一个。
    rig.plugins.script(host, "tmdb", |_| Some(nothing()));
    let answer = choose(&app, selected, json!({ "query": folder })).await;
    assert_eq!(answer.1["source"], "bangumi");
}

// DIFF-108：取不到分集时不写，否则整体替换会清掉原来的分集资料。
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_season_keeps_the_old_episodes() {
    let folder = "剧/Season 1";
    let seed = library("tmdb_tv").movie(ROOT, folder, "S01E01.mkv", &old("甲"));
    let rig = rig(seed).await;
    rig.plugins.script(rig.world.host(), "tmdb", |call| {
        if call["kind"] == "season" {
            Some(fail("trapped", ""))
        } else {
            tmdb(call)
        }
    });
    let app = rig.app().await;
    let before = rig.movies();
    let selected = id(&rig, "剧/Season 1/S01E01.mkv");
    let apply = json!({ "source_id": "7", "media_type": "tv" });
    for answer in [
        rescrape(&app, selected).await,
        on_folder(&app, "rescrape-folder", folder, json!({})).await,
        on_folder(&app, "apply-folder-scrape", folder, apply).await,
    ] {
        assert_eq!(
            detail(&answer),
            "没有取到分集资料，保留了原来的内容：TMDB 插件运行出错"
        );
    }
    assert_eq!(changed(&before, &rig), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn javdatabase_needs_its_own_library() {
    let only = "Javdatabase is only available for libraries using the javdatabase scraper";
    let folder = "SSIS-001";
    let extra = json!({ "code": "SSIS-001" });
    let seed = Seed::default()
        .library(ROOT, "javdatabase")
        .library(OTHER, "tmdb_movie")
        .movie(ROOT, folder, "SSIS-001.mkv", &extra)
        .movie(OTHER, folder, "SSIS-001.mkv", &extra);
    let rig = rig(seed).await;
    rig.plugins.script(rig.world.host(), "javdatabase", |call| {
        let raw = json!({ "title": "片", "director": "导演" });
        let fields = json!({ "title": "片", "scraper-source": "javdatabase",
            "source-id": "SSIS-001", "scraper-raw": raw.to_string(),
            "cast": [], "crew": [], "studios": [] });
        Some(match call["op"].as_str().unwrap() {
            "detail" => found(fields),
            _ => resolved(fields, true, false),
        })
    });
    let app = rig.app().await;
    let chosen = json!({ "scraper": "javdatabase", "source_id": "SSIS-001",
        "source": "javdatabase", "query": "SSIS-001" });
    let movies = rig.movies();
    let other = movies[&format!("{OTHER}/{folder}/SSIS-001.mkv")]["id"].as_i64();
    let mut elsewhere = chosen.clone();
    elsewhere["media_root"] = json!(OTHER);
    assert_eq!(
        detail(&choose(&app, other.unwrap(), chosen.clone()).await),
        only
    );
    for route in [
        "rescrape-folder-manual",
        "apply-folder-scrape",
        "search-scrape",
    ] {
        let answer = on_folder(&app, route, folder, elsewhere.clone()).await;
        assert_eq!(detail(&answer), only, "{route}");
    }
    let fetch = |library: &str| format!("/api/javdb/fetch?code=SSIS-001&media_root={library}");
    assert_eq!(
        app.post(&fetch(OTHER), Value::Null).await.json()["detail"],
        only
    );
    assert_eq!(rig.plugins.calls(), []);

    let raw = json!({ "title": "片", "director": "导演" });
    assert_eq!(app.post(&fetch(ROOT), Value::Null).await.json(), raw);
    let selected = id(&rig, "SSIS-001/SSIS-001.mkv");
    assert_eq!(choose(&app, selected, chosen.clone()).await.0, 200);
    // 详情页按影片自己的番号读这份资料。
    let cache = &rig.rows("javdb_cache")[0];
    assert_eq!(cache["code"], "SSIS-001");
    let cached: Value = serde_json::from_str(cache["data"].as_str().unwrap()).unwrap();
    assert_eq!(cached, raw);
    let answer = on_folder(&app, "rescrape-folder-manual", folder, chosen).await;
    assert_eq!(answer.0, 200, "{answer:?}");
    let missing = app.post("/api/javdb/fetch", Value::Null).await;
    assert_eq!(missing.status, 422);
    assert_eq!(missing.json()["detail"][0]["loc"], json!(["query", "code"]));
}

// DIFF-065：某个来源搜索出错时，照常给出其他来源的结果，并说明是谁、为什么。
#[tokio::test(flavor = "multi_thread")]
async fn a_broken_source_does_not_hide_the_others() {
    let rig = rig(library("auto").plugin("mysite", "plugin.wasm")).await;
    let host = rig.world.host();
    let hit = |call: &Value| {
        let name = call["ctx"]["scraper_name"].clone();
        Some(found(
            json!([{ "source": "x", "source-id": "1", "title": name, "score": 8.0 }]),
        ))
    };
    for name in ["bangumi", "javdatabase", "mysite"] {
        rig.plugins.script(host, name, hit);
    }
    rig.plugins.script(host, "tmdb", move |call| {
        if call["ctx"]["scraper_name"] == "tmdb_tv" {
            Some(fail("trapped", ""))
        } else {
            hit(call)
        }
    });
    let app = rig.app().await;
    let titles = |body: Value| {
        let app = &app;
        async move {
            let answer = app.post("/api/search-scrape", body).await.json();
            let results = answer["results"].as_array().unwrap().clone();
            results
                .into_iter()
                .map(|item| item["title"].clone())
                .collect::<Vec<_>>()
        }
    };
    let all = json!({ "query": "片", "scraper": "auto", "media_root": ROOT });
    assert_eq!(
        titles(all).await,
        ["tmdb_movie", "tmdb_collection", "bangumi"]
    );
    assert_eq!(
        titles(json!({ "query": "片", "scraper": "mysite" })).await,
        ["mysite"]
    );
    assert_eq!(titles(json!({ "query": "片" })).await, ["tmdb_movie"]);

    let errors = |path: &'static str, body: Value| {
        let app = &app;
        async move { app.post(path, body).await.json().get("errors").cloned() }
    };
    let reason = json!([{ "scraper": "tmdb_tv", "detail": "TMDB 插件运行出错" }]);
    let search = |scraper| json!({ "query": "片", "scraper": scraper, "media_root": ROOT });
    let failed = errors("/api/search-scrape", search("auto")).await;
    assert_eq!(failed, Some(reason.clone()));
    assert_eq!(errors("/api/search-scrape", search("bangumi")).await, None);
    // 背景图逐个条目去取，同一个原因只说一次。
    let item = |id, kind| json!({ "source": "tmdb", "source_id": id, "media_type": kind });
    let shows = json!({ "results": [item(1, "tv"), item(2, "tv")] });
    assert_eq!(errors("/api/search-backdrops", shows).await, Some(reason));
    let calls = rig.plugins.calls();
    assert!(calls
        .iter()
        .all(|(_, call)| call["ctx"]["bypass_cache"] == false));
}

/// 浏览器关掉页面后，操作照样做完。
#[tokio::test(flavor = "multi_thread")]
async fn leaving_the_page_does_not_stop_the_work() {
    let rig = rig(library("tmdb_movie").movie(ROOT, "片", "a.mkv", &json!({}))).await;
    let held = hold_details(&rig);
    let app = rig.app().await;
    let selected = id(&rig, "片/a.mkv");
    let request = choose(
        &app,
        selected,
        json!({ "scraper": "tmdb_movie", "source_id": "8" }),
    );
    let gave_up = tokio::time::timeout(Duration::from_millis(500), request).await;
    assert!(gave_up.is_err());
    held.store(false, Ordering::SeqCst);
    eventually("the movie is matched", || {
        row(&rig.movies(), "片/a.mkv")["tmdb_id"] == 8
    })
    .await;
}

/// 等应答期间数据库被恢复或影片被删除时不写，告诉用户重来。
#[tokio::test(flavor = "multi_thread")]
async fn a_movie_that_is_gone_is_not_written() {
    let seed = library("tmdb_movie")
        .movie(ROOT, "片", "a.mkv", &json!({}))
        .movie(ROOT, "片", "b.mkv", &json!({}));
    let rig = rig(seed).await;
    let held = hold_details(&rig);
    let app = rig.app().await;
    let by_id = json!({ "scraper": "tmdb_movie", "source_id": "8" });
    let (a, b) = (id(&rig, "片/a.mkv"), id(&rig, "片/b.mkv"));
    let (answer, ()) = tokio::join!(choose(&app, a, by_id.clone()), async {
        eventually("the source is asked", || !rig.plugins.calls().is_empty()).await;
        rig.edit(&format!("DELETE FROM movies WHERE id={a}"));
        held.store(false, Ordering::SeqCst);
    });
    assert_eq!(
        detail(&answer),
        "影片在刮削期间被移动或删除，没有写入，请刷新后再试"
    );

    held.store(true, Ordering::SeqCst);
    let before = rig.movies();
    let (answer, ()) = tokio::join!(choose(&app, b, by_id), async {
        eventually("the source is asked", || rig.plugins.calls().len() > 1).await;
        let kind = contracts::events::EventType::DatabaseRestored;
        rig.world
            .host()
            .emit(kind, "database", json!({ "restore_id": "r" }));
    });
    assert_eq!(
        answer,
        (503, json!({ "detail": "数据库刚从备份恢复，请刷新后再试" }))
    );
    held.store(false, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(changed(&before, &rig), Vec::<String>::new());
}

/// 按编号取资料的请求一直等到放行。
fn hold_details(rig: &Rig) -> Arc<AtomicBool> {
    let held = Arc::new(AtomicBool::new(true));
    let is_held = Arc::clone(&held);
    rig.plugins.script(rig.world.host(), "tmdb", move |call| {
        tokio::task::block_in_place(|| {
            while is_held.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        tmdb(call)
    });
    held
}

/// 自动刮削还在进行时用户自己匹配了影片，以用户的为准。
#[tokio::test(flavor = "multi_thread")]
async fn a_choice_made_during_a_scan_is_kept() {
    let seed = library("tmdb_movie")
        .movie(ROOT, "片", "a.mkv", &json!({}))
        .movie(ROOT, "片", "b.mkv", &json!({}));
    let rig = rig(seed).await;
    let held = Arc::new(AtomicBool::new(true));
    let is_held = Arc::clone(&held);
    rig.plugins.script(rig.world.host(), "tmdb", move |call| {
        tokio::task::block_in_place(|| {
            while call["op"] == "resolve" && is_held.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        let other = json!({ "title": "别的片", "source-id": "9", "tmdb-id": 9, "tmdb-type": "movie",
            "scraper-source": "tmdb" });
        if call["op"] == "resolve" {
            Some(resolved(other, true, false))
        } else {
            tmdb(call)
        }
    });
    let app = rig.app().await;
    rig.scanned(ROOT, "watcher");
    eventually("the scan asks", || !rig.plugins.calls().is_empty()).await;
    let selected = id(&rig, "片/b.mkv");
    let by_id = json!({ "scraper": "tmdb_movie", "source_id": "8" });
    assert_eq!(choose(&app, selected, by_id).await.0, 200);
    let chosen = rig.movies();
    held.store(false, Ordering::SeqCst);
    let task = rig.finished(1).await;
    assert_eq!(task.result["skipped"], 1, "{:?}", task.result);
    assert_eq!(changed(&chosen, &rig), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn malformed_requests_match_python() {
    let rig = rig(library("tmdb_movie")).await;
    let app = rig.app().await;
    for case in golden("metadata_manual/http_errors.json")
        .as_array()
        .unwrap()
    {
        let request = &case["request"];
        let path = request["path"].as_str().unwrap();
        if path.ends_with("/cover") {
            continue;
        }
        let body = match (request.get("json"), request["content"].as_str()) {
            (Some(body), _) => body.to_string(),
            (None, text) => text.unwrap_or("").to_owned(),
        };
        let sent = Request::post(path).header("content-type", "application/json");
        let reply = app.send(sent.body(Body::from(body)).unwrap()).await;
        let expected = &case["response"];
        assert_eq!(reply.status.as_u16(), expected["status"], "{case}");
        // 500 的正文由网关统一改成 Python 的文本。
        if expected["status"] != 500 {
            assert_eq!(reply.json(), expected["json"], "{case}");
        }
    }
}
