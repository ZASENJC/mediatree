//! 金标查询结果和录制的 HTTP 语料，经过完整的路由层回放。

mod common;

use serde_json::{json, Value};

use common::{corpus, corpus_cases, read_json, replay, repo, uri, without_random_cover};

/// 每个金标数据集对应的路径；不经 HTTP 提供或属于 user-state 的返回 `None`。
fn route_of(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "movies" => "/api/movies",
        "search" => "/api/search",
        "tree" => "/api/folders",
        "specials" => "/api/folder/specials",
        "detail" => "/api/detail",
        "categories" => "/api/categories",
        "library_passwords" => "/api/library-passwords",
        "library_settings_all" => "/api/library-settings",
        "review_queue" => "/api/review-queue",
        _ => return None,
    })
}

/// 路由的回答与金标不同的数据集：金标录的是 Python 查询函数的返回值。
fn answered_by_the_route(name: &str) -> Option<(u16, Value)> {
    Some(match name {
        "detail_missing" => (404, json!({ "detail": "Movie not found" })),
        "specials_other_root" => (400, json!({ "detail": "media_root disabled" })),
        "search_empty_q" => (200, json!({ "movies": [], "total": 0 })),
        // DIFF-025：没有成员的分类是空列表。
        "movies_category_empty_ids" | "movies_category_missing" => {
            (200, json!({ "movies": [], "total": 0 }))
        }
        _ => return None,
    })
}

#[tokio::test]
async fn every_golden_dataset_matches() {
    let (_world, app) = common::golden().await;
    let cases = read_json(&repo().join("rust/crates/mt-store/tests/fixtures/catalog/cases.json"));
    let mut compared = 0;
    for case in cases["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let kind = case["kind"].as_str().unwrap();
        // 不分库的合并树由 `reads.rs` 的 DIFF-021 用例代替。
        let Some(path) = route_of(kind).filter(|_| name != "folder_tree_all") else {
            continue;
        };
        let mut path = path.to_owned();
        let mut query = Vec::new();
        for (key, value) in case["args"].as_object().into_iter().flatten() {
            let value = value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned);
            if key == "id" {
                path = format!("{path}/{value}");
            } else {
                query.push((key.as_str(), value));
            }
        }
        let query: Vec<_> = query.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let reply = app.get(&uri(&path, &query)).await;

        let (status, expected) = answered_by_the_route(name).unwrap_or_else(|| {
            let file = format!("fixtures/golden/catalog_queries/{name}.json");
            let golden = read_json(&repo().join(file));
            let wrapped = if kind == "tree" {
                json!({ "tree": with_new_titles(golden) })
            } else {
                golden
            };
            (200, wrapped)
        });
        assert_eq!(reply.status, status, "{name}");
        assert_eq!(
            without_random_cover(reply.json()),
            without_random_cover(expected),
            "{name}"
        );
        compared += 1;
    }
    assert_eq!(compared, 63);
}

/// DIFF-106 改变的标题：路径、录制的、现在的。
const NEW_TITLES: [(&str, &str, &str); 8] = [
    // 没刮削，显示去掉集号的片名。
    (
        "Anime/[ANi] Sousou no Frieren - 01 [1080P][Baha][WEB-DL][AAC AVC][CHT]",
        "[ANi] Sousou no Frieren - 01 [1080P][Baha][WEB-DL][AAC AVC][CHT]",
        "Sousou no Frieren",
    ),
    (
        "Anime/[ANi] Sousou no Frieren - 02 [1080P][Baha][WEB-DL][AAC AVC][CHT]",
        "[ANi] Sousou no Frieren - 02 [1080P][Baha][WEB-DL][AAC AVC][CHT]",
        "Sousou no Frieren",
    ),
    // 分类目录，下级的标题各不相同。
    ("Anime", "黑客帝国", "Anime"),
    ("JAV", "ABP123", "JAV"),
    ("Movies", "The Matrix 1999", "Movies"),
    // 分类目录，只有一个普通子目录。
    ("Movies/2019", "The Matrix 1999", "2019"),
    // 直接放着标题不同的影片。
    ("Pct", "100% Real", "Pct"),
    ("Under", "Under Score", "Under"),
];

fn with_new_titles(mut nodes: Value) -> Value {
    for node in nodes.as_array_mut().unwrap() {
        let changed = NEW_TITLES.iter().find(|(path, ..)| node["path"] == *path);
        if let Some((path, recorded, title)) = changed {
            assert_eq!(node["display_title"], *recorded, "{path}");
            node["display_title"] = json!(title);
        }
        node["children"] = with_new_titles(node["children"].take());
    }
    nodes
}

#[tokio::test]
async fn every_recorded_read_matches_byte_for_byte() {
    let (_world, app) = corpus().await;
    let mut compared = 0;
    for case in corpus_cases() {
        let id = case["case_id"].as_str().unwrap();
        let read = case["request"]["method"] == "GET" || id.contains("library_verify.missing");
        if !read {
            continue;
        }
        let reply = replay(&app, &case).await;
        let expected = case["response"]["body"]["text"].as_str().unwrap();
        assert_eq!(case["response"]["status"], reply.status.as_u16(), "{id}");
        if case["unordered"] == true {
            // `ORDER BY RANDOM()`，只比较集合（DIFF-012）。
            let sorted = |body: Value| {
                let mut movies: Vec<String> = body["movies"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(Value::to_string)
                    .collect();
                movies.sort();
                movies
            };
            let expected: Value = serde_json::from_str(expected).unwrap();
            assert_eq!(sorted(reply.json()), sorted(expected), "{id}");
        } else if case["volatile"].to_string().contains("random_cover") {
            let mut expected: Value = serde_json::from_str(expected).unwrap();
            expected["tree"] = with_new_titles(expected["tree"].take());
            assert_eq!(
                without_random_cover(reply.json()).to_string(),
                without_random_cover(expected).to_string(),
                "{id}"
            );
        } else {
            assert_eq!(reply.text(), expected, "{id}");
        }
        compared += 1;
    }
    assert_eq!(compared, 25);
}

/// 语料里的写请求：成功的响应与录制相同，被拒绝的不产生任何写命令。
#[tokio::test]
async fn every_recorded_write_is_answered_as_recorded() {
    let (world, app) = corpus().await;
    let storaged = world.storaged();
    storaged.respond("catalog.categories.create", json!({ "id": 4 }));
    storaged.respond("catalog.folder.delete", json!({ "deleted": 1 }));
    let mut compared = 0;
    for case in corpus_cases() {
        let id = case["case_id"].as_str().unwrap();
        // 验证密码依赖真实写入，见 `reads.rs`；读回开关的那条见 `writes.rs`。
        let skipped = case["request"]["method"] == "GET"
            || id.contains("library_verify")
            || id == "catalog.folder_specials.save.normal";
        if skipped {
            continue;
        }
        let before = storaged.commands().len();
        let reply = replay(&app, &case).await;
        if id == "catalog.categories.create.missing-name" {
            // Python 抛 KeyError 回 500（DIFF-051）。
            assert_eq!(reply.status, 400, "{id}");
            assert_eq!(reply.text(), r#"{"detail":"name required"}"#);
        } else {
            assert_eq!(case["response"]["status"], reply.status.as_u16(), "{id}");
            let expected = case["response"]["body"]["text"].as_str().unwrap();
            assert_eq!(reply.text(), expected, "{id}");
        }
        let wrote = storaged.commands().len() > before;
        assert_eq!(wrote, reply.status == 200, "{id}");
        compared += 1;
    }
    assert_eq!(compared, 32);
}
