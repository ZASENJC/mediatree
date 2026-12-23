//! 已批准的差异：每条测的是批准后的行为，不是 Python 的旧行为。

mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use contracts::events::EventType;
use sdk::testkit::eventually;
use sdk::TaskState;
use serde_json::{json, Map, Value};
use support::{fail, found, nothing, resolved, Movies, Rig, Seed};

const ROOT: &str = "/media/library";
const OTHER: &str = "/media/other";
const APPLY: &str = "metadata.apply_scraped";

fn movie(folder: &str) -> Seed {
    Seed::default()
        .library(ROOT, "auto")
        .movie(ROOT, folder, "movie.mkv", &json!({}))
}

fn row<'a>(movies: &'a Movies, folder: &str) -> &'a Map<String, Value> {
    &movies[&format!("{ROOT}/{folder}/movie.mkv")]
}

async fn scrape(rig: &Rig) -> sdk::Task {
    let _app = rig.app().await;
    rig.scanned(ROOT, "startup");
    rig.finished(1).await
}

// DIFF-058：关键词、类型和制片厂取整理后的列表，原始数据里的同名值从不生效。
#[tokio::test(flavor = "multi_thread")]
async fn raw_values_never_replace_the_collected_lists() {
    let rig = Rig::new(movie("Show")).await;
    rig.plugins.script(rig.world.host(), "tmdb", |_| {
        let raw = json!({ "genre": "原始", "keywords": "原始", "studios": "原始" });
        Some(resolved(
            json!({
                "title": "Show", "source-id": "1", "scraper-source": "tmdb",
                "genre": "动作, 科幻", "keywords": "", "studios": ["甲", "乙"],
                "scraper-raw": raw.to_string(),
            }),
            true,
            false,
        ))
    });
    scrape(&rig).await;
    let movies = rig.movies();
    let movie = row(&movies, "Show");
    assert_eq!(movie["genre"], "动作, 科幻");
    assert_eq!(movie["studios"], "甲, 乙");
    assert_ne!(movie["keywords"], "原始");
}

// DIFF-060：`auto` 按 ID 精确命中时也写齐类型、制片厂等六列，与按标题命中的一样。
#[tokio::test(flavor = "multi_thread")]
async fn an_exact_id_match_fills_every_column() {
    let columns = [
        "content_rating",
        "genre",
        "javdb_thumbnails",
        "status",
        "studios",
        "tagline",
    ];
    let mut found = Vec::new();
    for folder in ["The Matrix tt0133093", "The.Matrix.1999.1080p.BluRay.x264"] {
        let rig = Rig::new(movie(folder)).await;
        scrape(&rig).await;
        let movies = rig.movies();
        let movie = row(&movies, folder);
        assert_eq!(movie["tmdb_id"], 603);
        found.push(columns.map(|column| movie[column].clone()));
    }
    assert_eq!(found[0], found[1]);
    for (column, value) in columns.iter().zip(&found[0]) {
        assert!(
            value.as_str().is_some_and(|text| !text.is_empty()),
            "{column}"
        );
    }
}

// DIFF-061：列表接口原样返回数据库里的演员表，所以写进去的必须是编码一次的 JSON 数组。
#[tokio::test(flavor = "multi_thread")]
async fn the_cast_is_stored_as_one_json_array() {
    let rig = Rig::new(movie("The Matrix tt0133093")).await;
    scrape(&rig).await;
    let movies = rig.movies();
    for column in ["cast", "crew"] {
        let stored = row(&movies, "The Matrix tt0133093")[column]
            .as_str()
            .unwrap();
        let people: Vec<Map<String, Value>> = serde_json::from_str(stored).unwrap();
        assert!(people[0]["name"]
            .as_str()
            .is_some_and(|name| !name.is_empty()));
    }
}

// DIFF-062：改成 `none` 后先等刮削停下再清空，之后不再有写入；清空包括待审两列，特殊集不动。
// DIFF-076：类型、关键词等六列一起清空。
#[tokio::test(flavor = "multi_thread")]
async fn turning_scraping_off_stops_it_before_clearing() {
    let review = json!({ "pending_review": 1, "review_candidates": "{}", "genre": "旧", "keywords": "旧",
        "studios": "旧", "tagline": "旧", "status": "旧", "content_rating": "旧" });
    let mut seed = Seed::default()
        .library(ROOT, "none")
        .library(OTHER, "tmdb_movie");
    for n in 0..40 {
        seed = seed.movie(ROOT, &format!("Show {n}"), "movie.mkv", &review);
    }
    let mut special = review.clone();
    special["content_role"] = json!("special");
    seed = seed.movie(ROOT, "Show 0", "bonus.mkv", &special).movie(
        OTHER,
        "Show 0",
        "movie.mkv",
        &review,
    );
    // 设置已经改成 `none`，但刮削在这之前就开始了。
    let rig = Rig::new(seed).await;
    let _app = rig.app().await;
    let host = rig.world.host();
    let platform = rig.world.platform();
    let new = sdk::NewTask::new("scrape", format!("library:{ROOT}"), "manual");
    let sdk::Started::Created(running) = platform.tasks().start(new).await.unwrap() else {
        panic!("the task is new");
    };
    let id = running.id().to_owned();
    let data = json!({ "media_root": ROOT, "scraper": "none" });
    host.emit(
        EventType::LibrarySettingsChanged,
        &format!("library:{ROOT}"),
        data,
    );
    eventually("cancelling is asked for", || running.is_cancelled()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let cleared = || rig.world.storaged().args_of("metadata.clear_scraped");
    assert!(cleared().is_empty(), "it waits until the task has stopped");
    running.finish_cancelled().await.unwrap();
    eventually("the library is cleared", || !cleared().is_empty()).await;
    eventually("the event is done", || {
        host.committed(EventType::LibrarySettingsChanged) > 0
    })
    .await;

    assert_eq!(
        cleared(),
        [json!({ "media_root": ROOT, "reason": "scraper_disabled" })]
    );
    let task = host.tasks().into_iter().find(|task| task.id == id).unwrap();
    assert_eq!(task.state, TaskState::Cancelled);
    for (path, movie) in rig.movies() {
        let kept = path.ends_with("bonus.mkv") || path.starts_with(OTHER);
        assert_eq!(movie["pending_review"], i32::from(kept), "{path}");
        for column in [
            "review_candidates",
            "genre",
            "keywords",
            "studios",
            "tagline",
            "status",
            "content_rating",
        ] {
            assert_eq!(movie[column].is_null(), !kept, "{path}: {column}");
        }
    }
    // 之后的扫描不再刮削，也不建任务，否则扫描状态报 `done` 而不是 `disabled`。
    rig.scanned(ROOT, "manual");
    eventually("the scan is handled", || {
        host.committed(EventType::ScanCompleted) > 0
    })
    .await;
    assert_eq!(host.tasks().len(), 1);
    assert!(rig.plugins.calls().is_empty());
}

// DIFF-076：显式清除同样清空六列，但保留待审状态。
#[tokio::test(flavor = "multi_thread")]
async fn an_explicit_clear_covers_the_six_columns() {
    let columns = [
        "genre",
        "keywords",
        "studios",
        "tagline",
        "status",
        "content_rating",
    ];
    let mut old = json!({ "title": "旧", "pending_review": 1, "review_candidates": "{}" });
    for column in columns {
        old[column] = json!("旧");
    }
    let media = tempfile::tempdir().unwrap();
    let library = media.path().join("library");
    std::fs::create_dir(&library).unwrap();
    let library = library.to_str().unwrap();
    let seed = Seed::default()
        .library(library, "auto")
        .movie(library, "Show", "movie.mkv", &old);
    let rig = Rig::build(None, seed, media.path().to_owned()).await;
    let app = rig.app().await;
    let reply = app
        .post("/api/library/clear", json!({ "media_root": library }))
        .await;
    let message = format!("Cleared scraped data for {library}");
    assert_eq!(reply.json(), json!({ "ok": true, "message": message }));
    let movies = rig.movies();
    let movie = movies.values().next().unwrap();
    assert!(movie["title"].is_null());
    assert!(columns.iter().all(|column| movie[*column].is_null()));
    assert_eq!(movie["pending_review"], 1);
    assert_eq!(movie["review_candidates"], "{}");
}

// DIFF-063：`scraper_api_concurrency` 改完立即生效，正在跑的任务也用新的上限。
#[tokio::test(flavor = "multi_thread")]
async fn the_api_limit_changes_at_once() {
    let mut seed = Seed::default().library(ROOT, "tmdb_movie");
    for n in 0..60 {
        seed = seed.movie(ROOT, &format!("Show {n}"), "movie.mkv", &json!({}));
    }
    let rig = Rig::new(seed).await;
    let host = rig.world.host();
    host.set_config("scrape_concurrency_per_library", json!(8));
    host.set_config("scrape_global_concurrency", json!(16));
    host.set_config("scraper_api_concurrency", json!(2));
    let (now, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (counted, highest) = (Arc::clone(&now), Arc::clone(&most));
    rig.plugins.provide(host, "tmdb", move |_| {
        let (now, most) = (Arc::clone(&counted), Arc::clone(&highest));
        async move {
            most.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(80)).await;
            now.fetch_sub(1, Ordering::SeqCst);
            nothing()
        }
    });
    rig.plugins.script(host, "bangumi", |_| Some(nothing()));
    let _app = rig.app().await;
    rig.scanned(ROOT, "startup");
    eventually("some are asked", || {
        rig.plugins.calls_of("tmdb", "resolve").len() > 8
    })
    .await;
    assert_eq!(most.load(Ordering::SeqCst), 2);
    host.set_config("scraper_api_concurrency", json!(6));
    eventually("more run", || most.load(Ordering::SeqCst) > 2).await;
    rig.finished(1).await;
    // 换上限的瞬间，旧名额里的两个可以和新的并存。
    assert!(most.load(Ordering::SeqCst) <= 8);
}

// DIFF-064：刮削器不可用时回退到默认的 `auto`，不让媒体库停摆。
// DIFF-014：旧的 Python 插件不能运行，正在用它的媒体库同样回退。
#[tokio::test(flavor = "multi_thread")]
async fn an_unusable_scraper_falls_back_to_the_default() {
    for (scraper, entrypoint) in [("gone", None), ("old_one", Some("plugin.py"))] {
        let mut seed = Seed::default().library(ROOT, scraper).movie(
            ROOT,
            "The Matrix tt0133093",
            "movie.mkv",
            &json!({}),
        );
        if let Some(entrypoint) = entrypoint {
            seed = seed.plugin(scraper, entrypoint);
        }
        let rig = Rig::new(seed).await;
        let task = scrape(&rig).await;
        assert_eq!(task.result["success"], 1, "{scraper}");
        let calls = rig.plugins.calls_of("tmdb", "resolve");
        assert_eq!(calls[0]["ctx"]["scraper_name"], "auto", "{scraper}");
    }
}

// DIFF-014：升级前用旧插件刮削好的影片原样保留，也不再联网。每次任务只说明一次原因。
#[tokio::test(flavor = "multi_thread")]
async fn a_library_that_used_a_python_plugin_says_so() {
    let kept = json!({ "title": "旧资料", "cover_remote": "https://old.example/1.jpg",
        "scraper_source": "old_one", "source_id": "7" });
    let seed = Seed::default()
        .library(ROOT, "old_one")
        .plugin("old_one", "plugin.py")
        .movie(ROOT, "Kept", "movie.mkv", &kept)
        .movie(ROOT, "Lost", "movie.mkv", &json!({}))
        .movie(ROOT, "New", "movie.mkv", &json!({}));
    let rig = Rig::new(seed).await;
    let host = rig.world.host();
    rig.plugins.script(host, "bangumi", |_| Some(nothing()));
    rig.plugins.script(host, "tmdb", |call| {
        let fields = json!({ "title": "New", "cover-remote": "u", "source-id": "1",
            "scraper-source": "tmdb" });
        Some(match call["input"]["search_name"].as_str() {
            Some("New") => resolved(fields, true, false),
            _ => nothing(),
        })
    });
    let before = row(&rig.movies(), "Kept").clone();
    let app = rig.app().await;
    let notice = "“old_one”是旧的 Python 插件，需要按新格式重写后才能使用，\
                  这个媒体库已改用默认的刮削器";
    for (index, results) in [(1, (1, 1)), (2, (0, 1))] {
        rig.scanned(ROOT, "startup");
        let task = rig.finished(index).await;
        assert_eq!(task.state, TaskState::Done);
        let expected = json!([{ "message": notice, "count": 1 }]);
        assert_eq!(task.result["errors"], expected, "{index}");
        assert_eq!(task.result["scrape_errors"], 0);
        let (success, failed) = results;
        assert_eq!(task.result["success"], success, "{index}");
        assert_eq!(task.result["failed"], failed, "{index}");
    }
    assert_eq!(*row(&rig.movies(), "Kept"), before);
    let calls = rig.plugins.calls_of("tmdb", "resolve");
    assert!(calls
        .iter()
        .all(|call| call["input"]["search_name"] != "Kept"));
    assert!(rig.plugins.calls_of("old_one", "resolve").is_empty());

    let lost = row(&rig.movies(), "Lost")["id"].as_i64().unwrap();
    let uri = format!("/api/movies/{lost}/rescrape");
    let answer = app.post(&uri, json!({})).await;
    let detail = answer.json()["detail"].as_str().unwrap().to_owned();
    assert!(detail.ends_with(notice), "{detail}");
}

// DIFF-144：很短的片名连同年份交给来源，TMDB 没有时也这样交给 Bangumi。片名和目录名里的
// 一种语言完全相同，就不用用户再确认。
#[tokio::test(flavor = "multi_thread")]
async fn short_titles_are_passed_on_with_their_year() {
    let names = ["It (2017)", "她 Her (2013)"];
    let mut seed = Seed::default().library(ROOT, "tmdb_movie");
    for name in names {
        seed = seed.movie(ROOT, name, "movie.mkv", &json!({}));
    }
    let rig = Rig::new(seed).await;
    rig.plugins
        .script(rig.world.host(), "bangumi", |_| Some(nothing()));
    rig.plugins.script(rig.world.host(), "tmdb", |call| {
        let fields = json!({ "title": "她", "original-title": "Her", "source-id": "1",
            "scraper-source": "tmdb" });
        let is_her = call["input"]["search_name"] == "她 Her (2013)";
        Some(if is_her {
            resolved(fields, false, true)
        } else {
            nothing()
        })
    });
    let task = scrape(&rig).await;
    assert_eq!(
        (&task.result["success"], &task.result["failed"]),
        (&json!(1), &json!(1))
    );
    let asked = |plugin: &str| {
        let calls = rig.plugins.calls_of(plugin, "resolve");
        let names = calls
            .iter()
            .map(|call| call["input"]["search_name"].clone());
        names.collect::<Vec<_>>()
    };
    let mut films = asked("tmdb");
    films.sort_by_key(ToString::to_string);
    assert_eq!(films, names);
    assert_eq!(asked("bangumi"), ["It (2017)"]);
    let movies = rig.movies();
    let found = row(&movies, "她 Her (2013)");
    assert_eq!(found["title"], "她");
    assert_eq!(found["review_candidates"], Value::Null);
}

// DIFF-065：刮削出错不中断整库，但要记日志并累计 `scrape_errors`。
#[tokio::test(flavor = "multi_thread")]
async fn scrape_errors_are_counted_and_logged() {
    let seed = movie("Broken").movie(ROOT, "Fine", "movie.mkv", &json!({}));
    let rig = Rig::new(seed).await;
    rig.plugins
        .script(rig.world.host(), "bangumi", |_| Some(nothing()));
    rig.plugins.script(rig.world.host(), "tmdb", |call| {
        Some(if call["input"]["search_name"] == "Broken" {
            fail("trapped", "boom")
        } else {
            resolved(
                json!({ "title": "Fine", "source-id": "1", "scraper-source": "tmdb" }),
                true,
                false,
            )
        })
    });
    let mut process = rig.world.spawn(env!("CARGO_BIN_EXE_mod-metadata"), 1);
    process.wait_ready().await;
    rig.scanned(ROOT, "startup");
    let task = rig.finished(1).await;
    assert_eq!(task.state, TaskState::Done);
    assert_eq!(task.progress["scrape_errors"], 1);
    assert_eq!(
        (&task.result["success"], &task.result["failed"]),
        (&json!(1), &json!(1))
    );
    let logs = process.logs();
    let line = logs
        .lines()
        .find(|line| line.contains("a scraper plugin call failed"))
        .unwrap();
    assert!(
        line.contains("Crashed") && line.contains("Broken") && line.contains("auto"),
        "{line}"
    );
}

// DIFF-074：季海报只属于它自己的季，父目录、兄弟季和特殊集的封面都不动。
#[tokio::test(flavor = "multi_thread")]
async fn a_season_poster_stays_in_its_season() {
    let complete = json!({ "title": "旧", "cover_remote": "old", "tmdb_id": 7 });
    let seed = Seed::default()
        .library(ROOT, "tmdb_tv")
        .movie(ROOT, "剧/Season 1", "movie.mkv", &complete)
        .movie(ROOT, "剧/Season 2", "movie.mkv", &json!({}))
        .movie(
            ROOT,
            "剧/Season 2",
            "bonus.mkv",
            &json!({ "content_role": "special", "cover_remote": "old" }),
        )
        .movie(ROOT, "剧", "movie.mkv", &complete);
    let rig = Rig::new(seed).await;
    rig.plugins.script(rig.world.host(), "tmdb", |call| {
        let fields = json!({ "title": "剧", "source-id": "7", "tmdb-id": 7, "tmdb-type": "tv",
            "scraper-source": "tmdb", "cover-remote": "https://image.tmdb.org/s2.jpg" });
        Some(if call["op"] == "resolve" {
            resolved(fields, true, false)
        } else {
            nothing()
        })
    });
    scrape(&rig).await;
    let commands = rig.world.storaged().args_of(APPLY);
    let folders: Vec<_> = commands.iter().map(|args| &args["folder_levels"]).collect();
    assert_eq!(folders, ["剧/Season 2"]);
    let movies = rig.movies();
    let target = row(&movies, "剧/Season 2");
    for (path, movie) in &movies {
        let expected = if movie["id"] == target["id"] {
            "https://image.tmdb.org/s2.jpg"
        } else {
            "old"
        };
        assert_eq!(movie["cover_remote"], expected, "{path}");
    }
    assert_eq!(rig.applied()[0]["movie_ids"], json!([target["id"]]));
}

// DIFF-077：自动刮削换了来源时，旧来源的专用 ID 和链接一起失效。
#[tokio::test(flavor = "multi_thread")]
async fn a_new_source_drops_the_ids_of_the_old_one() {
    let old = json!({ "scraper_source": "javdatabase", "source_id": "ABC-1", "javdb_id": "ABC-1",
        "javdb_url": "https://www.javdatabase.com/movies/abc-1/" });
    let seed = Seed::default().library(ROOT, "auto").movie(
        ROOT,
        "The Matrix tt0133093",
        "movie.mkv",
        &old,
    );
    let rig = Rig::new(seed).await;
    scrape(&rig).await;
    let movies = rig.movies();
    let movie = row(&movies, "The Matrix tt0133093");
    assert_eq!(
        (&movie["scraper_source"], &movie["tmdb_id"]),
        (&json!("tmdb"), &json!(603))
    );
    assert!(movie["javdb_id"].is_null(), "{}", movie["javdb_id"]);
    assert!(movie["javdb_url"].is_null(), "{}", movie["javdb_url"]);
}

// DIFF-073：并季只数同一个字面父目录里的季。目录名里的 `_` 不是通配符。
#[tokio::test(flavor = "multi_thread")]
async fn a_similar_directory_does_not_shift_the_episodes() {
    const TITLES: [&str; 3] = ["第 1 集", "第 2 集", "第 3 集"];
    let done = |episode: i64| {
        json!({ "title": "剧", "cover_remote": "u", "tmdb_id": 7, "tmdb_type": "tv",
            "tmdb_season": 1, "tmdb_episode": episode })
    };
    for (similar, real) in [(true, false), (false, true), (true, true)] {
        let mut seed = Seed::default().library(ROOT, "tmdb_tv").movie(
            ROOT,
            "剧_/Season 2",
            "S02E01.mkv",
            &json!({}),
        );
        if similar {
            seed = seed.movie(ROOT, "剧X/Season 1", "S01E01.mkv", &done(1));
        }
        if real {
            seed = seed
                .movie(ROOT, "剧_/Season 1", "S01E01.mkv", &done(1))
                .movie(ROOT, "剧_/Season 1", "S01E02.mkv", &done(2));
        }
        let rig = Rig::new(seed).await;
        rig.plugins.script(rig.world.host(), "tmdb", |call| {
            let args = call["args_json"].as_str().unwrap_or("{}");
            let args: Value = serde_json::from_str(args).unwrap();
            let episodes: Vec<_> = (1..=3)
                .map(|n| json!({ "episode_number": n, "name": TITLES[n - 1] }))
                .collect();
            Some(match call["kind"].as_str() {
                None => resolved(
                    json!({ "title": "剧", "tmdb-id": 7, "tmdb-type": "tv", "source-id": "7",
                        "scraper-source": "tmdb" }),
                    true,
                    false,
                ),
                Some("season") if args["season_num"] == 1 => found(json!({ "episodes": episodes })),
                Some(_) => nothing(),
            })
        });
        let _app = rig.app().await;
        rig.scanned(ROOT, "startup");
        rig.finished(1).await;
        let movies = rig.movies();
        let target = &movies[&format!("{ROOT}/剧_/Season 2/S02E01.mkv")];
        let expected = if real {
            json!([1, 3, "第 3 集"])
        } else {
            json!([null, null, null])
        };
        let actual = ["tmdb_season", "tmdb_episode", "episode_title"].map(|column| &target[column]);
        assert_eq!(json!(actual), expected, "similar: {similar}, real: {real}");
    }
}

// DIFF-109：令牌失效时停下并提示，不悄悄改用 Bangumi，否则较差的结果会被当作已完成。
// 清空令牌之后就只用 Bangumi。
#[tokio::test(flavor = "multi_thread")]
async fn a_rejected_token_stops_the_task() {
    for (scraper, rejected) in [("auto", true), ("tmdb_tv", true), ("auto", false)] {
        let seed = Seed::default()
            .library(ROOT, scraper)
            .movie(ROOT, "Show", "movie.mkv", &json!({}))
            .movie(ROOT, "Other", "movie.mkv", &json!({}));
        let rig = Rig::new(seed).await;
        let host = rig.world.host();
        rig.plugins.script(host, "tmdb", move |_| {
            // 没有令牌时插件不请求，直接回答没有。
            Some(if rejected {
                fail("unauthorized", "401")
            } else {
                nothing()
            })
        });
        rig.plugins.script(host, "bangumi", |call| {
            let title = &call["input"]["search_name"];
            let fields = json!({ "title": title, "source-id": "9", "scraper-source": "bangumi" });
            Some(resolved(fields, true, false))
        });
        let task = scrape(&rig).await;
        let sources: Vec<_> = rig
            .movies()
            .values()
            .map(|movie| movie["scraper_source"].clone())
            .collect();
        if rejected {
            assert_eq!(task.state, TaskState::Failed);
            let expected =
                "TMDB 拒绝了访问凭据，请检查设置里的令牌是否正确，或清空令牌，只用 Bangumi";
            assert_eq!(task.error, expected);
            assert_eq!(json!(sources), json!([null, null]));
            assert!(rig.plugins.calls_of("bangumi", "resolve").is_empty());
        } else {
            assert_eq!(task.state, TaskState::Done);
            assert_eq!(json!(sources), json!(["bangumi", "bangumi"]));
        }
    }
}

/// Bangumi 总能搜到一部。
fn by_bangumi(call: &Value) -> axum::response::Response {
    let title = &call["input"]["search_name"];
    let fields = json!({ "title": title, "source-id": "9", "scraper-source": "bangumi" });
    resolved(fields, true, false)
}

// DIFF-108：指定了编号的影片，来源出错时不改用别的来源搜到的结果，恢复后的下一次刮削补上。
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_id_lookup_never_tries_another_source() {
    let (none, down) = (json!({}), "upstream");
    let by_id = json!({ "tmdb_id": 7, "tmdb_type": "movie" });
    let by_bangumi_id = json!({ "bangumi_id": "8" });
    // 媒体库的刮削器、目录、影片行、哪个来源怎么回答、最后用了谁的结果。
    let cases = [
        ("auto", "Show [tmdbid=603]", &none, "tmdb", down, None),
        (
            "auto",
            "Show tt0133093",
            &none,
            "tmdb",
            "rate-limited",
            None,
        ),
        ("auto", "Show", &by_id, "tmdb", down, None),
        ("tmdb_tv", "Show", &by_id, "tmdb", down, None),
        ("bangumi", "Show", &by_bangumi_id, "bangumi", down, None),
        // 404 和没有配置令牌都是没有结果，不是出错。
        (
            "auto",
            "Show [tmdbid=603]",
            &none,
            "tmdb",
            "",
            Some("bangumi"),
        ),
        ("auto", "Show", &none, "tmdb", down, Some("bangumi")),
        // 出错的来源没有指定编号。
        (
            "bangumi",
            "Show [tmdbid=603]",
            &none,
            "bangumi",
            down,
            Some("tmdb"),
        ),
    ];
    let checks = cases.map(|(scraper, folder, extra, broken, code, used)| async move {
        let label = format!("{scraper} {folder} {extra} {code}");
        let seed = Seed::default()
            .library(ROOT, scraper)
            .movie(ROOT, folder, "movie.mkv", extra);
        let rig = Rig::new(seed).await;
        let recovered = Arc::new(AtomicUsize::new(0));
        for plugin in ["tmdb", "bangumi"] {
            let recovered = Arc::clone(&recovered);
            rig.plugins.script(rig.world.host(), plugin, move |call| {
                let is_broken = plugin == broken && recovered.load(Ordering::SeqCst) == 0;
                Some(match code {
                    "" if is_broken => nothing(),
                    code if is_broken => fail(code, "HTTP 错误"),
                    _ if plugin == "bangumi" => by_bangumi(call),
                    _ => resolved(
                        json!({ "title": "Show", "tmdb-id": 603, "scraper-source": "tmdb" }),
                        true,
                        false,
                    ),
                })
            });
        }
        let _app = rig.app().await;
        rig.scanned(ROOT, "startup");
        let task = rig.finished(1).await;
        let source = || row(&rig.movies(), folder)["scraper_source"].clone();
        assert_eq!(task.state, TaskState::Done, "{label}");
        assert_eq!(source(), json!(used), "{label}");
        if used.is_some() {
            return;
        }
        let other = if broken == "tmdb" { "bangumi" } else { "tmdb" };
        assert!(rig.plugins.calls_of(other, "resolve").is_empty(), "{label}");
        assert_eq!(task.result["failed"], 1, "{label}");

        recovered.store(1, Ordering::SeqCst);
        rig.scanned(ROOT, "watcher");
        rig.finished(2).await;
        assert_eq!(source(), broken, "{label}");
    });
    futures_util::future::join_all(checks).await;
}

// DIFF-108：来源暂停期间，指定了编号的影片也留给下一次。
#[tokio::test(flavor = "multi_thread")]
async fn a_paused_source_holds_movies_with_an_id() {
    let folders = ["A", "B", "C", "D", "E [tmdbid=603]"];
    let seed = folders
        .into_iter()
        .fold(Seed::default().library(ROOT, "auto"), |seed, folder| {
            seed.movie(ROOT, folder, "movie.mkv", &json!({}))
        });
    let rig = Rig::new(seed).await;
    let host = rig.world.host();
    host.set_config("scrape_concurrency_per_library", json!(1));
    rig.plugins
        .script(host, "tmdb", |_| Some(fail("resource-exhausted", "")));
    rig.plugins
        .script(host, "bangumi", |call| Some(by_bangumi(call)));
    let task = scrape(&rig).await;
    let movies = rig.movies();
    let sources = folders.map(|folder| row(&movies, folder)["scraper_source"].clone());
    let used = json!("bangumi");
    assert_eq!(
        sources,
        [used.clone(), used.clone(), used.clone(), used, Value::Null]
    );
    let told = |message: &str| json!({ "message": message, "count": 1 });
    let summary = task.result["errors"].as_array().unwrap();
    assert!(
        summary.contains(&told("TMDB 无法连接，已改用 Bangumi")),
        "{summary:?}"
    );
    let held = told("TMDB 无法连接，指定了编号的影片留给下一次");
    assert!(summary.contains(&held), "{summary:?}");
}

// DIFF-108：插件说明的原因给用户看。上传的插件写什么都有可能，只当一行纯文本，注明是谁说的。
#[tokio::test(flavor = "multi_thread")]
async fn the_plugin_explains_what_went_wrong() {
    let blocked = "Bangumi 拒绝了访问，可能要求人机验证或限制了当前网络";
    let long = format!("第一行\n<b>第二行</b>\u{202e}\u{7}{}", "长".repeat(300));
    let shown = format!(
        "my_site 网站返回错误或无法连接。插件说明：第一行 <b>第二行</b> {}…",
        "长".repeat(200 - 15)
    );
    let cases = [
        ("bangumi", blocked.to_owned(), blocked.to_owned()),
        ("my_site", long, shown),
    ];
    let checks = cases.map(|(name, message, shown)| async move {
        let seed = Seed::default()
            .library(ROOT, name)
            .plugin("my_site", "plugin.wasm")
            .movie(ROOT, "Show", "movie.mkv", &json!({}));
        let rig = Rig::new(seed).await;
        rig.plugins
            .script(rig.world.host(), "tmdb", |_| Some(nothing()));
        rig.plugins.script(rig.world.host(), name, move |_| {
            Some(fail("upstream", &message))
        });
        let task = scrape(&rig).await;
        let expected = json!([{ "message": shown, "count": 1 }]);
        assert_eq!(task.result["errors"], expected);
    });
    futures_util::future::join_all(checks).await;
}
