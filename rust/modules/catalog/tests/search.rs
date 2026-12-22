//! 拼音搜索与健康检查，数据来自录制 HTTP 语料的数据库。

mod common;

use sdk::testkit::eventually;
use sdk::EventType;
use serde_json::{json, Value};

use common::{corpus, mount, uri, variant_db, world, NO_MEDIA};

fn ids(page: &Value) -> Vec<i64> {
    let movies = page["movies"].as_array().unwrap();
    movies.iter().map(|m| m["id"].as_i64().unwrap()).collect()
}

#[tokio::test]
async fn chinese_titles_are_found_by_full_spelling_and_by_initials() {
    let (_world, app) = corpus().await;
    let search = async |q: &str, extra: &[(&str, &str)]| {
        let query = [&[("q", q)], extra].concat();
        app.get(&uri("/api/search", &query)).await.json()
    };
    let by_title = search("葬送的芙莉莲", &[]).await;
    assert!(!ids(&by_title).is_empty());
    for q in ["zsdfll", "zangsong", "ZangSong", "zang song", "fulilian"] {
        let page = search(q, &[]).await;
        let mut found = ids(&page);
        let mut expected = ids(&by_title);
        found.sort_unstable();
        expected.sort_unstable();
        assert_eq!(found, expected, "{q}");
        assert_eq!(page["total"], by_title["total"], "{q}");
        // 与原有搜索返回的影片字段相同。
        let same = by_title["movies"]
            .as_array()
            .unwrap()
            .iter()
            .find(|movie| movie["id"] == page["movies"][0]["id"]);
        assert_eq!(Some(&page["movies"][0]), same, "{q}");
    }
    let nothing = json!({ "movies": [], "total": 0 });
    assert_eq!(search("zslfll", &[]).await, nothing);
    assert_eq!(search("zangsong", &[("field", "staff")]).await, nothing);
    let elsewhere = [("media_root", "fixtures/upstream")];
    assert_eq!(search("zangsong", &elsewhere).await, nothing);
    let here = [("media_root", "fixtures/media")];
    assert_eq!(search("zangsong", &here).await["total"], by_title["total"]);
}

/// DIFF-026：没有搜索词时接口返回空结果，查询函数返回全部正片。
#[tokio::test]
async fn an_empty_search_finds_nothing_but_the_query_lists_everything() {
    let (world, app) = common::golden().await;
    for query in [
        "",
        "?q=",
        "?q=&field=staff&limit=5&media_root=/media/library",
    ] {
        let reply = app.get(&format!("/api/search{query}")).await;
        assert_eq!(reply.status, 200, "{query}");
        assert_eq!(reply.text(), r#"{"movies":[],"total":0}"#, "{query}");
    }
    let (conn, _) = mt_store::open_and_migrate(&world.dir().join("browser.db")).unwrap();
    let all = mt_store::queries::search_movies(&conn, "", "", 100, 0, "").unwrap();
    let main = "SELECT COUNT(*) FROM movies WHERE COALESCE(content_role, 'main') != 'special'";
    let main: i64 = conn.query_row(main, [], |row| row.get(0)).unwrap();
    assert_eq!((all.total, all.movies.len()), (main, 20));
}

/// DIFF-095：原有命中在前，拼音命中接在后面，两段合起来翻页。
#[tokio::test]
async fn pinyin_matches_follow_the_original_ones_across_pages() {
    let (_world, app) = corpus().await;
    // `so` 是 Sousou 的一部分，也是“送”的拼音开头。
    let page = async |limit: i64, offset: i64| {
        let query = format!("/api/search?q=so&limit={limit}&offset={offset}");
        app.get(&query).await.json()
    };
    let all = page(-1, 0).await;
    let titles: Vec<_> = all["movies"]
        .as_array()
        .unwrap()
        .iter()
        .map(|movie| movie["title"].as_str().unwrap())
        .collect();
    assert_eq!(all["total"], 4);
    assert_eq!(
        titles[..2],
        ["Sousou no Frieren - 01", "Sousou no Frieren - 02"]
    );
    assert_eq!(titles[2..], ["葬送的芙莉莲"; 2]);
    let mut collected = Vec::new();
    for offset in 0..5 {
        let one = page(1, offset).await;
        assert_eq!(one["total"], 4);
        collected.extend(ids(&one));
    }
    assert_eq!(collected, ids(&all));
    assert_eq!(ids(&page(2, 1).await), ids(&all)[1..3]);
}

#[tokio::test]
async fn the_index_is_rebuilt_after_a_restore() {
    let (world, app) = corpus().await;
    let search = "/api/search?q=zangsong";
    assert_eq!(app.get(search).await.json()["total"], 2);
    let seq = world
        .host()
        .emit(EventType::DatabaseRestored, "", json!({}));
    let committed = || world.host().committed(EventType::DatabaseRestored) >= seq;
    eventually("the event is handled", committed).await;
    assert_eq!(app.get(search).await.json()["total"], 2);
}

#[tokio::test]
async fn library_health_lists_what_needs_attention() {
    let (_world, app) = corpus().await;
    let reply = app
        .get("/api/library/health?media_root=fixtures/media")
        .await;
    assert_eq!(reply.status, 200);
    let report = reply.json();
    assert_eq!(report["media_root"], "fixtures/media");
    for kind in [
        "duplicates",
        "missing_episodes",
        "unscraped",
        "missing_cover",
        "pending_review",
    ] {
        let listed = report[kind].as_array().unwrap().len();
        assert_eq!(report["counts"][kind], listed, "{kind}");
    }
    assert_eq!(report["counts"]["unscraped"], 20);
    let first = json!({
        "id": 5,
        "title": "葬送的芙莉莲 - EP01",
        "code": "S-01",
        "path": "Anime/葬送的芙莉莲/Season 1/葬送的芙莉莲 S01E01.mkv",
    });
    assert_eq!(report["unscraped"][3], first);

    let summary = app
        .get("/api/library/health?media_root=fixtures/media&summary=1")
        .await
        .json();
    let expected = json!({ "media_root": "fixtures/media", "counts": report["counts"] });
    assert_eq!(summary, expected);
}

#[tokio::test]
async fn library_health_groups_duplicates_and_names_the_missing_episodes() {
    let world = world(&variant_db("diff_021.db"), NO_MEDIA).await;
    let app = mount(&world).await;
    let reply = app
        .get("/api/library/health?media_root=/media/library3")
        .await;
    let report = reply.json();
    let copy = |id: i64, path: &str| json!({ "id": id, "title": "Dune", "code": "DUNE", "path": path, "size": null });
    let duplicates = json!([{
        "key": "tmdb:movie:438631",
        "title": "Dune",
        "movies": [copy(103, "Dune/1080p.mkv"), copy(104, "Dune/2160p.mkv")],
    }]);
    assert_eq!(report["duplicates"], duplicates);
    let gaps = json!([{
        "folder": "Gap", "title": "Gap", "season": 1, "present": [1, 2, 5], "missing": [3, 4],
    }]);
    assert_eq!(report["missing_episodes"], gaps);
}

#[tokio::test]
async fn library_health_checks_the_library_like_other_routes() {
    let (_world, app) = corpus().await;
    for (query, status, detail) in [
        ("", 400, "media_root required"),
        ("?media_root=/media/none", 404, "media_root not found"),
    ] {
        let reply = app.get(&format!("/api/library/health{query}")).await;
        assert_eq!(reply.status, status);
        assert_eq!(reply.json(), json!({ "detail": detail }));
    }
}
