//! 写路由发给 storaged 的命令、发布的事件，以及失败时的回答。

mod common;

use axum::http::Method;
use catalog::Catalog;
use sdk::testkit::{Reply, TestApp, TestWorld};
use sdk::EventType;
use serde_json::{json, Value};

use common::{golden, golden_db, mount, world, NO_MEDIA};

const ROOT: &str = "/media/library";

fn assert_answer(reply: &Reply, status: u16, body: &str) {
    assert_eq!((reply.status.as_u16(), reply.text()), (status, body));
}

/// 发送请求，要求成功且只写一条命令，返回命令名和参数。
async fn written(
    (world, app): &(TestWorld, TestApp<Catalog>),
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (String, Value) {
    let before = world.storaged().commands().len();
    let reply = app.request(method, uri, body).await;
    assert_eq!(reply.status, 200, "{uri}: {}", reply.text());
    let commands = world.storaged().commands();
    assert_eq!(commands.len(), before + 1, "{uri}");
    let command = commands.last().unwrap();
    (command.name.clone(), command.args.clone())
}

#[tokio::test]
async fn each_route_sends_exactly_the_documented_arguments() {
    let module = golden().await;
    let expected = [
        (
            Method::PUT,
            "/api/movies/1",
            json!({ "title": "新", "duration": null, "path": "/etc/passwd", "id": 9 }),
            "catalog.movie.edit",
            json!({ "movie_id": 1, "fields": { "title": "新", "duration": null } }),
        ),
        (
            Method::DELETE,
            "/api/movies/14",
            Value::Null,
            "catalog.movie.delete",
            json!({ "movie_id": 14 }),
        ),
        (
            Method::PUT,
            "/api/folder/edit",
            json!({ "folder": "Show", "media_root": ROOT, "fields": {
                "title": "新", "duration": 0, "release_date": "", "tmdb_id": 5,
            } }),
            "catalog.folder.edit",
            json!({ "folder_levels": "Show", "media_root": ROOT, "fields": { "title": "新" } }),
        ),
        (
            Method::POST,
            "/api/folder/watched",
            json!({ "folder": "Show", "media_root": ROOT }),
            "catalog.folder.set_watched",
            json!({ "folder_levels": "Show", "media_root": ROOT, "tag": "watched", "add": true }),
        ),
        // 没有给库时 Python 不校验，按目录名匹配所有库。
        (
            Method::POST,
            "/api/folder/watched",
            json!({ "folder": "Show", "watched": 0 }),
            "catalog.folder.set_watched",
            json!({ "folder_levels": "Show", "media_root": "", "tag": "watched", "add": false }),
        ),
        (
            Method::POST,
            "/api/folder/specials",
            json!({ "folder": "Show", "media_root": ROOT, "show_specials": 1 }),
            "catalog.folder_specials.set",
            json!({ "folder_levels": "Show", "media_root": ROOT, "show_specials": true }),
        ),
        (
            Method::POST,
            "/api/folder/specials",
            json!({ "folder": "Show", "media_root": ROOT, "show_specials": false }),
            "catalog.folder_specials.set",
            json!({ "folder_levels": "Show", "media_root": ROOT, "show_specials": false }),
        ),
        (
            Method::POST,
            "/api/folder/specials",
            json!({ "folder": "Show", "media_root": ROOT }),
            "catalog.folder_specials.set",
            json!({ "folder_levels": "Show", "media_root": ROOT, "show_specials": false }),
        ),
        (
            Method::POST,
            "/api/library-passwords",
            json!({ "media_root": ROOT }),
            "catalog.library_passwords.set",
            json!({ "media_root": ROOT, "password": "" }),
        ),
        (
            Method::POST,
            "/api/movies/1/tags",
            json!({ "tag": "a/b" }),
            "catalog.tags.add",
            json!({ "movie_id": 1, "tag": "a/b" }),
        ),
        (
            Method::DELETE,
            "/api/movies/1/tags/a%2Fb%20%E4%B8%AD",
            Value::Null,
            "catalog.tags.remove",
            json!({ "movie_id": 1, "tag": "a/b 中" }),
        ),
        (
            Method::DELETE,
            "/api/categories/3",
            Value::Null,
            "catalog.categories.delete",
            json!({ "id": 3 }),
        ),
        (
            Method::POST,
            "/api/review-queue/2/approve",
            Value::Null,
            "catalog.review.approve",
            json!({ "movie_id": 2 }),
        ),
        (
            Method::POST,
            "/api/review-queue/clear",
            Value::Null,
            "catalog.review.clear",
            json!({}),
        ),
    ];
    for (method, uri, body, command, args) in expected {
        let body = Some(body).filter(|body| !body.is_null());
        let sent = written(&module, method, uri, body).await;
        assert_eq!(sent, (command.to_owned(), args), "{uri}");
    }
}

#[tokio::test]
async fn refused_requests_write_nothing() {
    let (world, app) = golden().await;
    let refused = [
        (
            "/api/folder/edit",
            Method::PUT,
            json!({ "media_root": "/media/none" }),
            "folder required",
        ),
        (
            "/api/folder/edit",
            Method::PUT,
            json!({ "folder": "Show", "media_root": ROOT, "fields": { "title": "" } }),
            "No fields to update",
        ),
        (
            "/api/folder/edit",
            Method::PUT,
            json!({ "folder": "Show", "media_root": "/media/library2", "fields": { "title": "x" } }),
            "media_root disabled",
        ),
        (
            "/api/folder/delete",
            Method::POST,
            json!({ "folder": "Show" }),
            "media_root required",
        ),
        (
            "/api/movies/1",
            Method::PUT,
            json!({ "path": "x" }),
            "No fields to update",
        ),
        (
            "/api/movies/1/tags",
            Method::POST,
            json!({ "tag": "" }),
            "Bad Request",
        ),
        (
            "/api/categories",
            Method::POST,
            json!({ "name": "" }),
            "name required",
        ),
        (
            "/api/categories/2",
            Method::PUT,
            json!({ "movie_ids": [] }),
            "name required",
        ),
        (
            "/api/library-settings",
            Method::POST,
            json!({ "scraper": "auto" }),
            "media_root required",
        ),
    ];
    for (uri, method, body, detail) in refused {
        let reply = app.request(method, uri, Some(body)).await;
        assert_answer(&reply, 400, &json!({ "detail": detail }).to_string());
    }
    let reply = app.request(Method::DELETE, "/api/categories/x", None).await;
    assert_eq!(reply.status, 422);
    assert!(world.storaged().commands().is_empty());
}

/// DIFF-131
#[tokio::test]
async fn a_tag_needs_an_existing_movie() {
    let (world, app) = golden().await;
    let storaged = world.storaged();
    storaged.reject("catalog.tags.add", 404, "not_found");
    let uri = "/api/movies/999999/tags";
    let reply = app.post(uri, json!({ "tag": "favorite" })).await;
    assert_answer(&reply, 404, r#"{"detail":"Movie not found"}"#);
}

/// DIFF-132：一项不对就都不写；写成数字的字符串按数字存。
#[tokio::test]
async fn edits_keep_text_out_of_the_duration() {
    let module = golden().await;
    let edits = |fields: Value| {
        let folder = json!({ "folder": "Show", "media_root": ROOT, "fields": fields });
        [("/api/movies/1", fields), ("/api/folder/edit", folder)]
    };
    for (given, stored) in [
        (json!(120), json!(120)),
        (json!(12.5), json!(12.5)),
        (json!("120"), json!(120)),
        (json!(" 12.5 "), json!(12.5)),
    ] {
        for (uri, body) in edits(json!({ "duration": given })) {
            let (_, args) = written(&module, Method::PUT, uri, Some(body)).await;
            assert_eq!(args["fields"], json!({ "duration": stored }), "{uri}");
        }
    }

    let (world, app) = module;
    let before = world.storaged().commands().len();
    let number = "时长必须是数字，修改没有保存";
    for (field, value, detail) in [
        ("duration", json!("abc"), number),
        ("duration", json!("1h"), number),
        ("duration", json!("inf"), number),
        ("duration", json!("1e999"), number),
        ("duration", json!(true), number),
        ("duration", json!([1]), number),
        (
            "release_date",
            json!({ "y": 1 }),
            "发行日必须是文字，修改没有保存",
        ),
    ] {
        for (uri, body) in edits(json!({ "title": "新", field: value })) {
            let reply = app.request(Method::PUT, uri, Some(body)).await;
            assert_answer(&reply, 400, &json!({ "detail": detail }).to_string());
        }
    }
    let empty = json!({ "duration": "" });
    let reply = app.request(Method::PUT, "/api/movies/1", Some(empty)).await;
    assert_answer(&reply, 400, &json!({ "detail": number }).to_string());
    assert_eq!(world.storaged().commands().len(), before);
}

/// 创建时 `id` 为真值就按更新处理；回显保留请求体的键顺序和多余的键。
#[tokio::test]
async fn categories_echo_the_request() {
    let (world, app) = golden().await;
    let storaged = world.storaged();
    storaged.respond("catalog.categories.create", json!({ "id": 7 }));
    let reply = app
        .post("/api/categories", json!({ "x": 1, "id": 0, "name": "新" }))
        .await;
    assert_answer(&reply, 200, r#"{"x":1,"id":7,"name":"新"}"#);
    let created = storaged.args_of("catalog.categories.create");
    assert_eq!(created, [json!({ "name": "新", "movie_ids": [] })]);

    let reply = app
        .post("/api/categories", json!({ "name": "旧", "id": 3 }))
        .await;
    assert_answer(&reply, 200, r#"{"name":"旧","id":3}"#);
    let body = json!({ "id": 999, "name": "旧", "movie_ids": [2, 1] });
    let reply = app
        .request(Method::PUT, "/api/categories/2", Some(body))
        .await;
    assert_answer(&reply, 200, r#"{"id":2,"name":"旧","movie_ids":[2,1]}"#);
    let updated = storaged.args_of("catalog.categories.update");
    let expected = [
        json!({ "name": "旧", "movie_ids": [], "id": 3 }),
        json!({ "name": "旧", "movie_ids": [2, 1], "id": 2 }),
    ];
    assert_eq!(updated, expected);
}

#[tokio::test]
async fn library_settings_send_only_what_the_request_contains() {
    let module = golden().await;
    let uri = "/api/library-settings";
    let cases = [
        (json!({ "scraper": "" }), json!({}), "auto"),
        (
            json!({ "scraper": " None ", "tmdb_key": null, "password_hash": "" }),
            json!({ "scraper": " None ", "tmdb_key": null }),
            "none",
        ),
        (
            json!({ "scraper": "tmdb", "enabled": false, "password_hash": "h" }),
            json!({ "scraper": "tmdb", "enabled": false, "password_hash": "h" }),
            "tmdb",
        ),
    ];
    for (mut body, mut args, scraper) in cases {
        body["media_root"] = json!(ROOT);
        args["media_root"] = json!(ROOT);
        let sent = written(&module, Method::POST, uri, Some(body)).await;
        assert_eq!(sent, ("catalog.library_settings.save".to_owned(), args));
        let event = module.0.host().published().pop().unwrap();
        assert_eq!(event.kind, EventType::LibrarySettingsChanged);
        assert_eq!(event.key, format!("library:{ROOT}"));
        let expected = json!({ "media_root": ROOT, "scraper": scraper });
        assert_eq!(json!(event.data), expected);
    }
}

#[tokio::test]
async fn the_setup_wizard_saves_the_libraries_and_the_token() {
    let (world, app) = golden().await;
    let libraries = json!([{ "media_root": ROOT, "scraper": "auto", "password": "p" }]);
    let saved = json!({ "libraries": [{ "media_root": ROOT, "scraper": "auto" }] });
    world
        .storaged()
        .respond("catalog.setup.save", saved.clone());
    let body = json!({ "tmdb_access_token": " Bearer abc ", "libraries": libraries });
    let reply = app.post("/api/setup/save", body).await;
    assert_answer(&reply, 200, r#"{"ok":true,"scan_started":true}"#);
    assert_eq!(world.host().saved_tmdb_tokens(), ["abc"]);
    // 令牌只交给 host，不出现在写库的命令里。
    let args = world.storaged().args_of("catalog.setup.save");
    assert_eq!(args, [json!({ "libraries": libraries })]);
    let event = world.host().published().pop().unwrap();
    assert_eq!(event.kind, EventType::SetupCompleted);
    assert_eq!(event.key, format!("library:{NO_MEDIA}"));
    assert_eq!(event.data["libraries"], saved["libraries"]);

    // 旧字段名；空令牌表示不改。
    for body in [json!({ "tmdb_token": "old" }), json!({ "tmdb_token": " " })] {
        assert_eq!(app.post("/api/setup/save", body).await.status, 200);
    }
    assert_eq!(world.host().saved_tmdb_tokens(), ["abc", "old"]);
}

/// DIFF-102：媒体库没有全部存好就不碰令牌；每一步失败都说明原因，重新提交可以完成。
#[tokio::test]
async fn a_failed_setup_can_be_submitted_again() {
    let (world, app) = golden().await;
    let storaged = world.storaged();
    let submit = |roots: Value| {
        let libraries: Vec<Value> = roots
            .as_array()
            .unwrap()
            .iter()
            .map(|root| json!({ "media_root": root }))
            .collect();
        app.post(
            "/api/setup/save",
            json!({ "tmdb_access_token": "abc", "libraries": libraries }),
        )
    };
    for roots in [json!([ROOT, ""]), json!([ROOT, null])] {
        let reply = submit(roots).await;
        let detail = r#"{"detail":"第 2 个媒体库没有选择目录，设置没有保存"}"#;
        assert_answer(&reply, 400, detail);
    }
    assert!(storaged.commands().is_empty());

    storaged.reject("catalog.setup.save", 400, "invalid_arguments");
    let reply = submit(json!([ROOT])).await;
    let detail = r#"{"detail":"媒体库设置有误，没有保存，请检查后重新提交"}"#;
    assert_answer(&reply, 400, detail);
    storaged.reject("catalog.setup.save", 500, "sqlite_error");
    let reply = submit(json!([ROOT])).await;
    let detail = r#"{"detail":"媒体库设置没有保存，请重新提交"}"#;
    assert_answer(&reply, 500, detail);

    storaged.respond("catalog.setup.save", json!({ "libraries": [] }));
    world.host().set_down(true);
    let reply = submit(json!([ROOT])).await;
    let detail = r#"{"detail":"媒体库已保存，但 TMDB 令牌没有保存，请重新提交"}"#;
    assert_answer(&reply, 503, detail);
    world.host().set_down(false);
    assert!(world.host().saved_tmdb_tokens().is_empty());
    assert!(world.host().published().is_empty());

    assert_eq!(submit(json!([ROOT])).await.status, 200);
    assert_eq!(world.host().saved_tmdb_tokens(), ["abc"]);
    assert_eq!(world.host().published().len(), 1);
}

#[tokio::test]
async fn an_unpublished_event_does_not_fail_the_write() {
    let (world, app) = golden().await;
    world.host().set_down(true);
    let reply = app
        .post("/api/setup/save", json!({ "libraries": [] }))
        .await;
    assert_answer(&reply, 200, r#"{"ok":true,"scan_started":true}"#);
}

/// DIFF-101：目录名里的 `%`、`_` 原样交给 storaged，由它按字面匹配。
#[tokio::test]
async fn wildcards_in_a_folder_name_reach_storaged_unchanged() {
    let module = golden().await;
    let body = json!({ "folder": "100%_", "media_root": ROOT, "fields": { "title": "新" } });
    for (method, uri) in [
        (Method::PUT, "/api/folder/edit"),
        (Method::POST, "/api/folder/watched"),
        (Method::POST, "/api/folder/delete"),
    ] {
        let (_, args) = written(&module, method, uri, Some(body.clone())).await;
        assert_eq!(args["folder_levels"], "100%_", "{uri}");
        assert_eq!(args["media_root"], ROOT, "{uri}");
    }
}

#[tokio::test]
async fn deleting_a_folder_holds_the_library_lease() {
    let (world, app) = golden().await;
    let storaged = world.storaged();
    storaged.respond("catalog.folder.delete", json!({ "deleted": 3 }));
    let body = json!({ "folder": "Show", "media_root": ROOT });
    let reply = app.post("/api/folder/delete", body.clone()).await;
    assert_answer(&reply, 200, r#"{"ok":true,"deleted":3}"#);
    let commands = storaged.commands();
    let mut commands = commands.iter();
    let delete = commands.find(|command| command.name == "catalog.folder.delete");
    let delete = delete.unwrap();
    let args = json!({ "folder_levels": "Show", "media_root": ROOT });
    assert_eq!(delete.args, args);
    assert_eq!(delete.scope.as_deref(), Some("library:/media/library"));
    assert!(storaged.active_leases().is_empty());

    storaged.reject("catalog.folder.delete", 500, "internal");
    let reply = app.post("/api/folder/delete", body).await;
    assert_eq!(reply.status, 500);
    assert!(storaged.active_leases().is_empty());
}

#[tokio::test]
async fn writes_without_storaged_ask_the_user_to_retry() {
    let (world, app) = golden().await;
    world.storaged().set_down(true);
    let reply = app.request(Method::DELETE, "/api/movies/1", None).await;
    assert_answer(
        &reply,
        503,
        r#"{"detail":"存储服务暂不可用","code":"storage_unavailable"}"#,
    );
}

/// 保存密码：任何 JSON 值原样转交，由 storaged 判断；失败时不泄露原因。
#[tokio::test]
async fn a_password_of_the_wrong_type_is_left_to_storaged() {
    let (world, app) = golden().await;
    let storaged = world.storaged();
    storaged.reject("catalog.library_passwords.set", 400, "invalid_arguments");
    let body = json!({ "media_root": ROOT, "password": 1234 });
    let reply = app.post("/api/library-passwords", body.clone()).await;
    assert_eq!(reply.status, 500);
    assert_eq!(storaged.args_of("catalog.library_passwords.set"), [body]);
}

/// 旧格式的哈希在验证成功后换成新格式；换不成也不影响结果。
#[tokio::test]
async fn a_correct_password_upgrades_the_legacy_hash() {
    let world = world(&common::variant_db("diff_021.db"), NO_MEDIA).await;
    let app = mount(&world).await;
    let root = "/media/library3";
    let verify = |password: &str| {
        app.post(
            "/api/library-verify",
            json!({ "media_root": root, "password": password }),
        )
    };
    assert_answer(&verify("wrong").await, 200, r#"{"ok":false}"#);
    assert!(world.storaged().commands().is_empty());

    assert_answer(&verify("libpass123").await, 200, r#"{"ok":true}"#);
    let upgrade = "catalog.library_passwords.upgrade";
    let args = world.storaged().args_of(upgrade);
    assert_eq!(args.len(), 1);
    assert_eq!(args[0]["media_root"], root);
    let hash = args[0]["password_hash"].as_str().unwrap();
    assert!(mt_auth::verify_password("libpass123", hash).valid);
    assert_ne!(args[0]["previous_hash"], hash);

    world.storaged().reject(upgrade, 409, "conflict");
    assert_answer(&verify("libpass123").await, 200, r#"{"ok":true}"#);
}

#[tokio::test]
async fn saving_the_specials_switch_answers_with_the_current_state() {
    let (_world, app) = golden().await;
    let query = "folder=Show&media_root=/media/library";
    let current = app.get(&format!("/api/folder/specials?{query}")).await;
    let body = json!({ "folder": "Show", "media_root": ROOT, "show_specials": true });
    let saved = app.post("/api/folder/specials", body).await;
    assert_answer(&saved, 200, current.text());
}

#[tokio::test]
async fn the_golden_database_is_only_read() {
    let before = std::fs::read(golden_db()).unwrap();
    let (_world, app) = golden().await;
    app.get("/api/movies").await;
    assert!(before == std::fs::read(golden_db()).unwrap());
}
