//! 一次调用就能对照的金标：多来源搜索、按编号取资料、待确认的影片。

mod support;

use std::collections::BTreeMap;

use axum::http::StatusCode;
use sdk::testkit::Reply;
use serde_json::{json, Map, Value};
use support::{delta, found, golden, nothing, repository, resolved, Movies, Rig, Seed};

const LIBRARY: &str = "/media/b3b";

/// 金标里插入的影片。
fn inserted(golden: &Value) -> Seed {
    let rows = golden["insert_into_movies"].as_array().unwrap();
    rows.iter()
        .fold(Seed::default(), |seed, row| seed.insert("movies", row))
}

/// 改变的列，不看更新时间。
fn changes(before: &Movies, rig: &Rig) -> BTreeMap<String, Map<String, Value>> {
    let mut changed = delta(before, &rig.movies());
    for row in changed.values_mut() {
        row.remove("updated_at");
    }
    changed
}

/// 金标第 `step` 步的改变。
fn recorded(golden: &Value, step: usize) -> BTreeMap<String, Map<String, Value>> {
    let changed = golden["steps"][step]["movies_delta_by_path"].clone();
    let mut changed: BTreeMap<String, Map<String, Value>> =
        serde_json::from_value(changed).unwrap();
    for row in changed.values_mut() {
        row.remove("updated_at");
    }
    changed
}

fn detail(reply: &Reply) -> Value {
    reply.json()["detail"].clone()
}

/// 候选条目。插件的评分总是小数，`7` 写成 `7.0`（DIFF-129）。
fn candidates(results: &Value) -> Vec<Value> {
    let mut results = results.as_array().unwrap().clone();
    for result in &mut results {
        result["score"] = json!(result["score"].as_f64());
    }
    results
}

// DIFF-129
#[tokio::test(flavor = "multi_thread")]
async fn a_search_asks_the_sources_python_asks() {
    let rig = Rig::new(Seed::default().library(LIBRARY, "auto")).await;
    let app = rig.app().await;
    let golden = golden("metadata_orchestration/search_fanout.json");
    for case in golden["cases"].as_array().unwrap() {
        let label = format!("{} {}", case["scraper"], case["query"]);
        let body = json!({ "query": case["query"], "scraper": case["scraper"],
            "media_root": LIBRARY });
        let reply = app.post("/api/search-scrape", body).await;
        if case["error"].is_null() {
            let (actual, expected) = (candidates(&reply.json()["results"]), &case["results"]);
            assert_eq!(actual, candidates(expected), "{label}");
            assert!(reply.json().get("errors").is_none(), "{label}");
        } else {
            assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{label}");
            assert_eq!(detail(&reply), case["error"]["message"], "{label}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chosen_entry_is_written_like_python() {
    const ROOT: &str = "/media/golden-apply";
    let old = json!({ "title": "placeholder", "clean_title": "placeholder",
        "episode_overview": "old overview", "episode_still_local": "/x.jpg", "pending_review": 1 });
    let seed = Seed::default()
        .library(ROOT, "auto")
        .movie(ROOT, "The Matrix (1999)", "The.Matrix.1999.mkv", &old)
        .movie(ROOT, "Show", "Show.mkv", &json!({}));
    let rig = Rig::new(seed).await;
    let app = rig.app().await;
    let golden = golden("tmdb/tmdb.apply_write.json");
    for (folder, file, id, kind, expected) in [
        (
            "The Matrix (1999)",
            "The.Matrix.1999.mkv",
            "603",
            "movie",
            "replace_true",
        ),
        ("Show", "Show.mkv", "1399", "tv", "tv"),
    ] {
        let body = json!({ "media_root": ROOT, "folder": folder, "source": "tmdb",
            "source_id": id, "media_type": kind });
        let reply = app.post("/api/apply-folder-scrape", body).await;
        assert_eq!(
            reply.json()["affected"],
            golden[expected]["affected"],
            "{}",
            reply.json()
        );
        let movies = rig.movies();
        let actual = &movies[&format!("{ROOT}/{folder}/{file}")];
        for (column, expected) in golden[expected]["row"].as_object().unwrap() {
            let actual = match column.as_str() {
                // 封面由 artwork 模块在收到事件后写。
                "cover_local" => continue,
                "cast_count" | "crew_count" => {
                    let people = actual[&column[..4]].as_str().unwrap();
                    json!(serde_json::from_str::<Vec<Value>>(people).unwrap().len())
                }
                "scraper_raw" => {
                    let raw = actual[column].as_str().unwrap();
                    assert_eq!(expected["length"], raw.chars().count(), "{folder}");
                    continue;
                }
                _ => actual[column].clone(),
            };
            assert_eq!(&actual, expected, "{folder}: {column}");
        }
    }
}

/// 同一部电影再应用一次，只补上旧数据里没有的列。
#[tokio::test(flavor = "multi_thread")]
async fn a_real_database_is_completed_like_python() {
    let database = repository().join("fixtures/db/golden.db");
    let rig = Rig::build(Some(&database), Seed::default(), "fixtures".into()).await;
    let app = rig.app().await;
    let golden = golden("metadata_merge/movie_replay.json");
    let input = &golden["steps"][0]["input"];
    let before = rig.movies();
    let body = json!({ "folder": input["folder_levels"], "media_root": input["media_root"],
        "media_type": input["media_type"], "source": input["source"],
        "source_id": input["source_id"] });
    let reply = app.post("/api/apply-folder-scrape", body).await;
    assert_eq!(reply.json(), golden["steps"][0]["result"]);
    let mut actual = changes(&before, &rig);
    for row in actual.values_mut() {
        // 封面由 artwork 模块在收到事件后写回。
        assert_eq!(row.remove("cover_local"), Some(Value::Null));
    }
    assert_eq!(json!(actual), json!(recorded(&golden, 0)));
}

// DIFF-019：特殊集不进待审。
// DIFF-072：按影片重刮只写这一部。
// DIFF-078：精确匹配之后不再待审。
#[tokio::test(flavor = "multi_thread")]
async fn a_rescraped_movie_is_reviewed_like_python() {
    let golden = golden("metadata_merge/movie_review.json");
    let rig = Rig::new(inserted(&golden)).await;
    let app = rig.app().await;
    let first = format!("{LIBRARY}/剧场/Season 1/E01.mkv");
    let id_of = |path: &str| rig.movies()[path]["id"].as_i64().unwrap();
    let special = id_of(&format!("{LIBRARY}/剧场/Season 1/bonus.mkv"));
    for (step, id) in [-1, special].into_iter().enumerate() {
        let before = rig.movies();
        let reply = app
            .post(&format!("/api/movies/{id}/rescrape"), Value::Null)
            .await;
        assert_eq!(detail(&reply), golden["steps"][step]["result"]["error"]);
        assert!(delta(&before, &rig.movies()).is_empty());
    }
    let path = format!("/api/movies/{}/rescrape", id_of(&first));
    for (step, is_exact) in [(2, false), (3, true)] {
        rig.plugins.script(rig.world.host(), "tmdb", move |_| {
            let fields = json!({ "title": "XYZ", "tmdb-id": 42, "scraper-source": "保存源" });
            Some(resolved(fields, is_exact, !is_exact))
        });
        let before = rig.movies();
        let reply = app.post(&path, Value::Null).await;
        let mut expected = golden["steps"][step]["result"].clone();
        expected["affected"] = json!(1);
        assert_eq!(reply.json(), expected);
        let mut written = recorded(&golden, step).remove(&first).unwrap();
        if let Some(Value::String(review)) = written.get_mut("review_candidates") {
            // 这两个值是生成金标时填的，真实的刮削器不会给出。
            *review = review.replace("null", "\"\"").replace("别名", "保存源");
        }
        if is_exact {
            written.insert("pending_review".to_owned(), json!(0));
            written.insert("review_candidates".to_owned(), Value::Null);
        }
        assert_eq!(json!(changes(&before, &rig)), json!({ &first: written }));
    }
}

// DIFF-072：没有记录目录的影片也按影片写。Python 按目录写，目录是 `NULL` 时一部也写不到，却报告成功。
// DIFF-122：重新刮削时按文件名搜索。Python 只回答 `No folder name`。
#[tokio::test(flavor = "multi_thread")]
async fn a_movie_without_a_folder_is_written_alone() {
    let golden = golden("metadata_merge/nullable_folder.json");
    let rig = Rig::new(inserted(&golden)).await;
    rig.plugins.script(rig.world.host(), "tmdb", |call| {
        let is_chosen = call["op"] == "detail" && call["source_id"] == "603";
        Some(if is_chosen {
            found(json!({ "title": "本库影片", "cast": [], "crew": [], "studios": [] }))
        } else {
            nothing()
        })
    });
    rig.plugins
        .script(rig.world.host(), "bangumi", |_| Some(nothing()));
    let app = rig.app().await;
    // Python 只写到目录是空串的那一部，内容两部相同。
    let expected = recorded(&golden, 3).into_values().next().unwrap();
    let answers: Vec<_> = golden["steps"].as_array().unwrap().iter().collect();
    for (row, answers) in golden["insert_into_movies"]
        .as_array()
        .unwrap()
        .iter()
        .zip(answers.chunks(2))
    {
        let path = row["path"].as_str().unwrap();
        let before = rig.movies();
        let route = format!("/api/movies/{}", before[path]["id"]);
        let reply = app.post(&format!("{route}/rescrape"), Value::Null).await;
        assert_eq!(answers[0]["result"]["error"], "No folder name");
        assert_eq!(detail(&reply), "All scrapers failed: auto: no result");
        assert!(delta(&before, &rig.movies()).is_empty());

        let body = json!({ "scraper": "tmdb_movie", "source_id": "603" });
        let reply = app.post(&format!("{route}/manual-scrape"), body).await;
        assert_eq!(reply.json(), answers[1]["result"]);
        let written = changes(&before, &rig);
        assert_eq!(json!(written), json!({ path: expected }));
    }
}

/// 季资料里混着没有集号的条目：有集号的照常写完整，其余的不动。Python 在这里抛 `KeyError`，留下的是同样的内容。
#[tokio::test(flavor = "multi_thread")]
async fn an_entry_without_a_number_is_left_out() {
    let golden = golden("metadata_merge/episode_prefix_commit.json");
    let rig = Rig::new(inserted(&golden)).await;
    let step = &golden["steps"][0];
    let season = step["input"]["season_cache"].clone();
    rig.plugins.script(rig.world.host(), "tmdb", move |call| {
        match call["kind"].as_str() {
            Some("season") => Some(found(season.clone())),
            Some(_) => None,
            None => {
                let fields = json!({ "title": "剧", "tmdb-id": 1399, "tmdb-type": "tv",
                    "source-id": "1399", "scraper-source": "tmdb" });
                Some(resolved(fields, true, false))
            }
        }
    });
    let _app = rig.app().await;
    rig.scanned(LIBRARY, "startup");
    assert_eq!(rig.finished(1).await.result["success"], 1);
    let movies = rig.movies();
    let row = |name: &str| &movies[&format!("{LIBRARY}/剧场/Season 1/{name}.mkv")];
    let expected = recorded(&golden, 0).into_values().next().unwrap();
    assert!(expected.contains_key("cast") && expected.contains_key("tmdb_episode"));
    for (column, expected) in expected {
        assert_eq!(row("E01")[&column], expected, "{column}");
    }
    for column in ["tmdb_season", "tmdb_episode", "episode_title"] {
        assert_eq!(row("E02")[column], Value::Null, "{column}");
    }
}
