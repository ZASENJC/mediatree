//! 自动刮削任务。

mod support;

use std::collections::BTreeMap;

use sdk::TaskState;
use serde_json::{json, Map, Value};
use support::{delta, found, golden, nothing, resolved, Rig, Seed};

const ROOT: &str = "/media/library";

/// 真实插件的录制走完各条回退链，写进数据库的内容与 Python 相同。
#[tokio::test(flavor = "multi_thread")]
async fn the_ladder_matches_python() {
    let ladder = golden("metadata_orchestration/fixture_ladder.json");
    for rung in ladder["rungs"].as_array().unwrap() {
        let case = &rung["case"];
        let text = |name: &str| rung[name].as_str().unwrap();
        let movie = json!({ "code": rung["code"], "local_metadata": rung["local_metadata"] });
        let seed = Seed::default()
            .library(ROOT, text("library_scraper"))
            .movie(ROOT, text("folder_levels"), "movie.mkv", &movie);
        let rig = Rig::new(seed).await;
        let _app = rig.app().await;
        rig.scanned(ROOT, "startup");
        let task = rig.finished(1).await;
        assert_eq!(task.state, TaskState::Done, "{case}: {:?}", task.error);
        let movies = rig.movies();
        let movie = movies.values().next().unwrap();
        for (column, expected) in rung["observed"].as_object().unwrap() {
            // 封面由 artwork 模块在收到事件后写。
            if column != "cover_local" {
                assert_eq!(&movie[column], expected, "{case}: {column}");
            }
        }
        let has_cover = !rung["observed"]["cover_local"].is_null();
        assert_eq!(rig.applied().len(), usize::from(has_cover), "{case}");
    }
}

/// 放宽接受的整季：分集资料、演职员和待审内容都与 Python 相同。
#[tokio::test(flavor = "multi_thread")]
async fn a_relaxed_season_matches_python() {
    let golden = golden("metadata_merge/library_review.json");
    let mut seed = Seed::default();
    for row in golden["insert_into_movies"].as_array().unwrap() {
        seed = seed.insert("movies", row);
    }
    let rig = Rig::new(seed).await;
    rig.plugins.script(rig.world.host(), "tmdb", |call| {
        let fields = json!({
            "title": "XYZ", "tmdb-id": 1399, "tmdb-type": "tv", "scraper-source": "tmdb",
        });
        (call["op"] == "resolve").then(|| resolved(fields, false, true))
    });
    rig.artwork();
    let _app = rig.app().await;
    let before = rig.movies();
    rig.scanned("/media/b3b", "startup");
    rig.finished(1).await;
    let mut actual = delta(&before, &rig.movies());
    let mut expected: BTreeMap<String, Map<String, Value>> =
        serde_json::from_value(golden["steps"][0]["movies_delta_by_path"].clone()).unwrap();
    // DIFF-019：特殊集不进待审。
    expected
        .remove("/media/b3b/剧场/Season 1/bonus.mkv")
        .unwrap();
    for row in actual.values_mut().chain(expected.values_mut()) {
        assert!(row.remove("updated_at").is_some());
        if let Some(still) = row.get_mut("episode_still_local") {
            *still = json!(still.as_str().unwrap().ends_with(".jpg"));
        }
    }
    assert_eq!(json!(actual), json!(expected));
}

#[tokio::test(flavor = "multi_thread")]
async fn skipped_folders_match_python() {
    let golden = golden("metadata_orchestration/scan_skip_rules.json");
    let cases = golden["cases"].as_array().unwrap();
    for case in cases {
        let name = case["case"].as_str().unwrap();
        let local = json!({ "nfo": { "title": "本地标题", "plot": "简介" } }).to_string();
        let mut row = json!({ "content_role": case["row_content_role"] });
        for (column, value) in match name {
            "local_data_present" => vec![
                ("local_metadata", json!(local)),
                ("cover_local", json!("0011223344556677")),
            ],
            "local_metadata_only" => vec![("local_metadata", json!(local))],
            "complete_scraped_data" => vec![
                ("title", json!("T")),
                ("cover_remote", json!("u")),
                ("tmdb_id", json!(1)),
            ],
            "complete_via_source_id" => vec![
                ("title", json!("T")),
                ("cover_remote", json!("u")),
                ("source_id", json!("1")),
            ],
            _ => Vec::new(),
        } {
            row[column] = value;
        }
        let folder = case["row_folder_levels"].as_str().unwrap();
        // DIFF-122：媒体库根目录的影片也要刮削，见 `loose.rs`。
        if folder.is_empty() {
            continue;
        }
        // DIFF-130：本地资料齐全的也照样联网。
        let expected = match name {
            "local_data_present" => cases.iter().find(|c| c["case"] == "local_metadata_only"),
            _ => Some(case),
        };
        let expected = expected.unwrap();
        let media = tempfile::tempdir().unwrap();
        let root = media.path().to_str().unwrap();
        if row.get("local_metadata").is_some() {
            let folder = media.path().join(folder);
            std::fs::create_dir_all(&folder).unwrap();
            let nfo = "<movie><title>本地标题</title><plot>简介</plot></movie>";
            std::fs::write(folder.join("movie.nfo"), nfo).unwrap();
            std::fs::write(folder.join("movie.mkv"), "video").unwrap();
        }
        let seed =
            Seed::default()
                .library(root, "tmdb_movie")
                .movie(root, folder, "movie.mkv", &row);
        let rig = Rig::build(None, seed, media.path().to_owned()).await;
        rig.plugins
            .script(rig.world.host(), "tmdb", |_| Some(nothing()));
        rig.plugins
            .script(rig.world.host(), "bangumi", |_| Some(nothing()));
        let _app = rig.app().await;
        rig.scanned(root, "startup");
        let task = rig.finished(1).await;
        assert_eq!(
            task.state.as_str(),
            expected["progress"]["status"],
            "{name}"
        );
        for (key, wanted) in expected["progress"].as_object().unwrap() {
            let wanted = if wanted.is_null() { &json!(0) } else { wanted };
            if key != "status" {
                assert_eq!(&task.result[key], wanted, "{name}: {key}");
            }
        }
        let calls = rig.plugins.calls_of("tmdb", "resolve");
        let searched: Vec<_> = calls
            .iter()
            .map(|call| json!({ "search_name": call["input"]["search_name"] }))
            .collect();
        assert_eq!(json!(searched), expected["scraper_calls"], "{name}");
    }
}

/// 接受判定与待审标记的 17 个用例。
#[tokio::test(flavor = "multi_thread")]
async fn accepted_results_match_python() {
    let golden = golden("metadata_orchestration/accept_predicate.json");
    for case in golden["cases"].as_array().unwrap() {
        let label = format!("{} {}", case["case"], case["note"]);
        let payload = case["payload"].clone();
        let step = case["case"].as_str().unwrap();
        // 回退链里的搜索步骤只在 bangumi 之后出现。
        let library = if step.ends_with("_search") {
            "bangumi"
        } else {
            step
        };
        // 两个搜索步骤不经过刮削器对象，没有调用记录。
        let call = case["scraper_calls"].get(0);
        let code = call.map_or(json!("X-01"), |call| call["code"].clone());
        let seed = Seed::default()
            .library(ROOT, library)
            .plugin("plugin_x", "plugin.wasm")
            .movie(ROOT, "Show", "movie.mkv", &json!({ "code": code }));
        let rig = Rig::new(seed).await;
        let plugin = match library {
            "auto" | "tmdb_movie" => "tmdb",
            other => other,
        };
        for name in ["tmdb", "bangumi", "javdatabase", "plugin_x"] {
            let payload = payload.clone();
            let answers = name == plugin;
            let only_searches = step.strip_suffix("_search").map(str::to_owned);
            rig.plugins.script(rig.world.host(), name, move |call| {
                if let Some(scraper) = &only_searches {
                    // 搜索步骤在金标里走的是真实录制，其余步骤没有结果。
                    let wanted = call["ctx"]["scraper_name"] == scraper.as_str();
                    return (!wanted).then(nothing);
                }
                let flag = |name: &str| payload[name] == true;
                let fields = json!({
                    "title": payload["title"], "original-title": payload["original_title"],
                    "source-id": payload["source_id"], "scraper-source": payload["source"],
                });
                Some(if answers {
                    resolved(fields, flag("_exact_match"), flag("_search_match_passed"))
                } else {
                    nothing()
                })
            });
        }
        let _app = rig.app().await;
        rig.scanned(ROOT, "startup");
        rig.finished(1).await;

        let applied = rig.world.storaged().args_of("metadata.apply_scraped");
        assert_eq!(
            json!(applied.len()),
            json!(case["applied"].as_array().unwrap().len()),
            "{label}"
        );
        for (args, expected) in applied.iter().zip(case["applied"].as_array().unwrap()) {
            assert_eq!(args["replace"], expected["replace"], "{label}");
            assert_eq!(args["folder_levels"], expected["folder_levels"], "{label}");
            assert_eq!(args["fields"]["title"], expected["title"], "{label}");
        }
        let movies = rig.movies();
        let movie = movies.values().next().unwrap();
        assert_eq!(
            movie["pending_review"], case["pending_review_after"],
            "{label}"
        );
        let review = &case["review_candidates_after"];
        let parsed = |value: &Value| {
            value
                .as_str()
                .map(|text| serde_json::from_str::<Value>(text).unwrap())
        };
        assert_eq!(
            parsed(&movie["review_candidates"]),
            parsed(review),
            "{label}"
        );

        let Some(call) = call else { continue };
        let first = &rig.plugins.calls()[0].1["input"];
        assert_eq!(first["search_name"], call["search_name"], "{label}");
        assert_eq!(first["code"], call["code"], "{label}");
        assert_eq!(first["candidate_names"], call["candidate_names"], "{label}");
        let sent: Value = serde_json::from_str(first["movie_json"].as_str().unwrap()).unwrap();
        for key in call["movie_keys"].as_array().unwrap() {
            assert!(sent.get(key.as_str().unwrap()).is_some(), "{label}: {key}");
        }
    }
}

/// 只有手动扫描绕过插件的缓存。
#[tokio::test(flavor = "multi_thread")]
async fn only_a_manual_scan_bypasses_the_cache() {
    let seed =
        Seed::default()
            .library(ROOT, "tmdb_movie")
            .movie(ROOT, "Show", "movie.mkv", &json!({}));
    let rig = Rig::new(seed).await;
    for name in ["tmdb", "bangumi"] {
        rig.plugins
            .script(rig.world.host(), name, |_| Some(nothing()));
    }
    let _app = rig.app().await;
    let golden = golden("metadata_orchestration/entry_points.json");
    let entries = golden["entry_points"].as_array().unwrap().iter();
    // 其余几行是用户的单次操作，见 `manual.rs`。
    let scans = entries.filter(|entry| {
        let scrape = entry["scrape_entry"].as_str().unwrap();
        scrape.starts_with("scanner.scrape_for_library")
    });
    let mut expected = Vec::new();
    for (count, entry) in scans.enumerate() {
        rig.scanned(ROOT, entry["trigger"].as_str().unwrap());
        rig.finished(count + 1).await;
        expected.push(&entry["bypass_cache"]);
    }
    assert_eq!(expected.len(), 3);
    let calls = rig.plugins.calls_of("tmdb", "resolve");
    let bypassed: Vec<_> = calls
        .iter()
        .map(|call| &call["ctx"]["bypass_cache"])
        .collect();
    assert_eq!(bypassed, expected);
}

/// 本地第二季在 TMDB 上并在第一季里：接着第一季的集数往后对。
#[tokio::test(flavor = "multi_thread")]
async fn a_season_missing_upstream_continues_the_previous_one() {
    let seed = Seed::default()
        .library(ROOT, "tmdb_tv")
        .movie(ROOT, "剧/Season 2", "S02E01.mkv", &json!({}))
        .movie(ROOT, "剧/Season 1", "S01E01.mkv", &json!({}))
        .movie(ROOT, "剧/Season 1", "S01E02.mkv", &json!({}));
    let rig = Rig::new(seed).await;
    rig.plugins.script(rig.world.host(), "tmdb", |call| {
        let args: Value = serde_json::from_str(call["args_json"].as_str().unwrap_or("{}")).unwrap();
        let episode = |n: i64| json!({ "episode_number": n, "name": format!("第 {n} 集") });
        Some(match call["kind"].as_str() {
            None => resolved(
                json!({ "title": "剧", "tmdb-id": 7, "tmdb-type": "tv", "scraper-source": "tmdb", "source-id": "7" }),
                true,
                false,
            ),
            Some("season") if args["season_num"] == 1 => {
                found(json!({ "episodes": [episode(1), episode(2), episode(3)] }))
            }
            Some(_) => nothing(),
        })
    });
    let _app = rig.app().await;
    rig.scanned(ROOT, "startup");
    rig.finished(1).await;
    let movies = rig.movies();
    let second = &movies[&format!("{ROOT}/剧/Season 2/S02E01.mkv")];
    assert_eq!(second["episode_title"], "第 3 集");
    assert_eq!(
        (&second["tmdb_season"], &second["tmdb_episode"]),
        (&json!(1), &json!(3))
    );
}
