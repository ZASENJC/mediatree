//! 读路由的参数校验、错误文字，以及已批准的行为差异。

mod common;

use sdk::testkit::Reply;
use serde_json::{json, Value};

use common::{golden, golden_db, mount, variant_db, world, NO_MEDIA};

fn assert_answer(reply: &Reply, status: u16, body: &str) {
    assert_eq!((reply.status.as_u16(), reply.text()), (status, body));
}

fn child<'a>(nodes: &'a Value, name: &str) -> &'a Value {
    let found = nodes
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["name"] == name);
    found.unwrap_or_else(|| panic!("no node named {name} in {nodes}"))
}

#[tokio::test]
async fn bad_parameters_are_reported_in_signature_order() {
    let (_world, app) = golden().await;
    let reply = app
        .get("/api/movies?category_id=x&limit=&offset=1.5&unknown=1")
        .await;
    assert_eq!(reply.status, 422);
    let body = reply.json();
    let errors: Vec<_> = body["detail"]
        .as_array()
        .unwrap()
        .iter()
        .map(|error| (error["loc"][1].as_str().unwrap(), error["input"].clone()))
        .collect();
    let expected = [
        ("category_id", json!("x")),
        ("limit", json!("")),
        ("offset", json!("1.5")),
    ];
    assert_eq!(errors, expected);
}

#[tokio::test]
async fn unknown_and_disabled_libraries_are_refused() {
    let media = tempfile::tempdir().unwrap();
    std::fs::create_dir(media.path().join("anime")).unwrap();
    let world = world(&golden_db(), media.path()).await;
    let app = mount(&world).await;
    let reply = app
        .get("/api/folder/specials?folder=Show&media_root=/media/library")
        .await;
    assert_answer(&reply, 404, r#"{"detail":"media_root not found"}"#);
    let reply = app.get("/api/folder/specials?folder=Show").await;
    assert_answer(&reply, 400, r#"{"detail":"media_root required"}"#);
    // 浏览不校验库，未知的库就是空的。
    let reply = app.get("/api/folders?media_root=/media/none").await;
    assert_answer(&reply, 200, r#"{"tree":[]}"#);

    let (_world, app) = golden().await;
    let reply = app
        .get("/api/folder/specials?folder=Show&media_root=/media/library2")
        .await;
    assert_answer(&reply, 400, r#"{"detail":"media_root disabled"}"#);
}

#[tokio::test]
async fn new_libraries_appear_without_a_restart() {
    let media = tempfile::tempdir().unwrap();
    let base = media.path().to_str().unwrap();
    let world = world(&golden_db(), media.path()).await;
    let app = mount(&world).await;
    let empty = json!({ "items": [{
        "path": base, "label": "media", "movie_count": 0, "locked": false, "scraper": "auto",
    }] });
    assert_eq!(app.get("/api/media-roots").await.json(), empty);

    std::fs::create_dir(media.path().join("anime")).unwrap();
    let root = format!("{base}/anime");
    let listed = json!({ "items": [{
        "path": root, "label": "anime", "movie_count": 0, "locked": false, "scraper": "auto",
    }] });
    assert_eq!(app.get("/api/media-roots").await.json(), listed);
    let status = app.get("/api/setup/status").await.json();
    assert_eq!(status, json!({ "needs_setup": false, "roots": [root] }));
}

#[tokio::test]
async fn an_unreadable_database_is_reported_as_not_ready() {
    let world = world(&golden_db(), NO_MEDIA).await;
    std::fs::remove_file(world.dir().join("browser.db")).unwrap();
    assert!(catalog::Catalog::new(world.platform()).is_err());
}

/// DIFF-021：不同库的同名目录各自成树，不再合并计数。
#[tokio::test]
async fn folders_with_the_same_name_stay_in_their_library() {
    let world = world(&variant_db("diff_021.db"), NO_MEDIA).await;
    let app = mount(&world).await;
    let tree = app.get("/api/folders").await.json()["tree"].take();
    let names: Vec<_> = tree
        .as_array()
        .unwrap()
        .iter()
        .map(|n| &n["name"])
        .collect();
    assert_eq!(names, ["library", "library2", "library3"]);
    for (library, movies, specials) in [("library", 3, 2), ("library2", 1, 1), ("library3", 1, 1)] {
        let root = format!("/media/{library}");
        let wrapper = child(&tree, library);
        assert_eq!(wrapper["media_root"], root);
        let show = child(&wrapper["children"], "Show");
        assert_eq!(show["movie_count"], movies, "{library}");
        assert_eq!(show["special_count"], specials, "{library}");
        // 路径不带库名，`/api/movies?folder=Show` 才能匹配。
        assert_eq!(show["path"], "Show");

        let own = app.get(&format!("/api/folders?media_root={root}")).await;
        assert_eq!(&own.json()["tree"], &wrapper["children"], "{library}");
    }
}

/// DIFF-019：待确认列表不含特殊集。
#[tokio::test]
async fn the_review_queue_skips_specials() {
    let world = world(&variant_db("diff_019.db"), NO_MEDIA).await;
    let app = mount(&world).await;
    let queue = app.get("/api/review-queue").await.json();
    assert_eq!(queue["total"], 1);
    assert_eq!(queue["movies"].as_array().unwrap().len(), 1);
    assert_eq!(queue["movies"][0]["id"], 2);
}

/// DIFF-061：演职员在列表里是 JSON 文本，只有详情里是数组。
#[tokio::test]
async fn cast_is_text_in_lists_and_an_array_in_details() {
    let (_world, app) = golden().await;
    for uri in [
        "/api/movies?folder=Alpha",
        "/api/search?q=Alpha",
        "/api/favorites",
    ] {
        let page = app.get(uri).await.json();
        let movies = page["movies"].as_array().unwrap();
        assert!(!movies.is_empty(), "{uri}");
        assert!(movies.iter().all(|m| m["cast"].is_string()), "{uri}");
    }
    let detail = app.get("/api/detail/1").await.json();
    assert_eq!(detail["cast"][0]["name"], "Cast A");
    let specials = app
        .get("/api/folder/specials?folder=Show&media_root=/media/library&include_movies=1")
        .await
        .json();
    assert_eq!(specials["movies"][0]["cast"], json!([]));
}

/// DIFF-025：分类不存在时列表为空，而不是返回全部影片。
/// DIFF-024：负的 `limit` 不限量，负的 `offset` 当作 0。
#[tokio::test]
async fn listing_handles_unknown_categories_and_negative_paging() {
    let (_world, app) = golden().await;
    let empty = app.get("/api/movies?category_id=999999").await;
    assert_answer(&empty, 200, r#"{"movies":[],"total":0}"#);

    let all = app.get("/api/favorites").await;
    assert!(all.json()["total"].as_i64() > Some(0));
    let unbounded = app.get("/api/favorites?limit=-1&offset=-3").await;
    assert_answer(&unbounded, 200, all.text());
    let none = app.get("/api/favorites?limit=0").await.json();
    assert_eq!(none, json!({ "movies": [], "total": all.json()["total"] }));
}

/// DIFF-064：刮削器停用后，列表给出实际使用的，并注明原来保存的。
#[tokio::test]
async fn a_disabled_scraper_is_shown_as_a_fallback() {
    let (world, app) = golden().await;
    let settings = app.get("/api/library-settings").await.json();
    let rows = settings.as_array().unwrap();
    assert!(!rows.is_empty());
    assert!(rows
        .iter()
        .all(|row| row.get("scraper_fallback_from").is_none()));

    world
        .host()
        .set_config("enable_builtin_scraper_plugins", json!(false));
    for _ in 0..500 {
        let settings = app.get("/api/library-settings").await.json();
        if settings[0]["scraper"] == "none" {
            assert_eq!(settings[0]["media_root"], "/media/library");
            assert_eq!(settings[0]["scraper_fallback_from"], "auto");
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the configuration change never arrived");
}

/// DIFF-027：刮削缓存里有、影片自己没有的字段才补进详情；没有缓存时连键都不出现。
#[tokio::test]
async fn details_gain_fields_only_from_a_cached_scrape() {
    let (_world, app) = golden().await;
    let cached = app.get("/api/detail/1").await.json();
    assert_eq!(cached["director"], "Cached Director");
    assert_eq!(cached["javdb_comments"], json!(["cached comment"]));
    assert_eq!(cached["overview"], "alpha overview");
    let plain = app.get("/api/detail/12").await.json();
    let plain = plain.as_object().unwrap();
    for field in ["director", "studio", "javdb_comments"] {
        assert!(!plain.contains_key(field), "{field}");
    }
    assert_eq!(plain["genre"], Value::Null);
}

/// DIFF-029：库设置按存入顺序返回，标签按索引顺序返回，都不另外排序。
#[tokio::test]
async fn settings_and_tags_keep_the_database_order() {
    let (world, app) = golden().await;
    let (conn, _) = mt_store::open_and_migrate(&world.dir().join("browser.db")).unwrap();
    conn.execute_batch(
        "INSERT INTO library_settings (media_root) VALUES ('/z'), ('/a');
         INSERT INTO tags (movie_id, tag) VALUES (3, 'zeta'), (3, 'alpha');",
    )
    .unwrap();
    let settings = app.get("/api/library-settings").await.json();
    let rows = settings.as_array().unwrap().iter();
    let roots: Vec<_> = rows
        .map(|row| row["media_root"].as_str().unwrap())
        .collect();
    assert_eq!(roots, ["/media/library", "/media/library2", "/z", "/a"]);
    let tags = json!(["alpha", "zeta"]);
    assert_eq!(app.get("/api/detail/3").await.json()["tags"], tags);
    let page = app.get("/api/movies").await.json();
    let mut movies = page["movies"].as_array().unwrap().iter();
    assert_eq!(movies.find(|movie| movie["id"] == 3).unwrap()["tags"], tags);
}

/// 金标数据库给 `/media/library` 存的是占位哈希，`/media/library2` 没有密码。
///
/// DIFF-011：验证结果只供界面提示，密码不对也照样能读这个库。
#[tokio::test]
async fn library_passwords_are_checked_against_the_stored_hash() {
    let (world, app) = golden().await;
    let verify = |root: &str, password: Value| {
        app.post(
            "/api/library-verify",
            json!({ "media_root": root, "password": password }),
        )
    };
    let wrong = verify("/media/library", json!("anything")).await;
    assert_answer(&wrong, 200, r#"{"ok":false}"#);
    let movies = app.get("/api/movies?media_root=/media/library").await;
    assert!(movies.json()["total"].as_i64() > Some(0));
    let open = verify("/media/library2", json!("anything")).await;
    assert_answer(&open, 200, r#"{"ok":true}"#);
    let number = verify("/media/library", json!(1234)).await;
    assert_answer(&number, 200, r#"{"ok":false}"#);
    assert!(world.storaged().commands().is_empty());

    let missing = app.post("/api/library-verify", json!({})).await;
    assert_answer(&missing, 400, r#"{"detail":"Bad Request"}"#);
    let list = app.post("/api/library-verify", json!([1])).await;
    assert_answer(
        &list,
        422,
        r#"{"detail":[{"type":"dict_type","loc":["body"],"msg":"Input should be a valid dictionary","input":[1]}]}"#,
    );
}
