//! 换封面、换背景与内部接口。

#[path = "support/mod.rs"]
mod support;

use axum::body::Body;
use axum::http::{header, Request};
use image::ImageFormat;
use sdk::testkit::{Reply, TestApp};
use serde_json::{json, Value};
use support::{form, listing, picture, size, Fixture};

const NEW: &str = "https://image.tmdb.org/t/p/new.jpg";
const SET_MOVIE: &str = "artwork.set_movie_cover";
const SET_FOLDER: &str = "artwork.set_folder_cover";
const SET_BACKDROP: &str = "artwork.set_folder_backdrop";

type App = TestApp<artwork::Artwork>;

fn key(url: &str) -> String {
    artwork::keys::chosen(url)
}

async fn upload(app: &App, movie_id: i64, name: &str, content: &[u8]) -> Reply {
    let (content_type, body) = form(name, Some("cover.png"), content);
    let request = Request::post(format!("/api/movies/{movie_id}/cover"))
        .header(header::CONTENT_TYPE, content_type);
    app.send(request.body(Body::from(body)).unwrap()).await
}

fn folder(fixture: &Fixture, folder: &str, url: &str) -> Value {
    json!({ "folder": folder, "media_root": fixture.library(), "url": url })
}

// DIFF-049 与 DIFF-081：JSON 里的网址真正生效，数据库与响应里都是裸缓存键。
#[tokio::test]
async fn a_url_becomes_the_cover_of_one_movie() {
    let fixture = Fixture::new().await;
    fixture
        .upstream
        .image(NEW, picture(1000, 1500, ImageFormat::Png));
    let app = fixture.mount().await;
    let reply = app.post("/api/movies/1/cover", json!({ "url": NEW })).await;
    let expected = json!({ "ok": true, "cover_local": key(NEW), "cover_remote": NEW });
    assert_eq!((reply.status.as_u16(), reply.json()), (200, expected));
    assert_eq!(
        fixture.world.storaged().args_of(SET_MOVIE),
        [json!({ "movie_id": 1, "cover_local": key(NEW), "cover_remote": NEW })]
    );
    let cached = app.get(&format!("/api/cached-cover/{}", key(NEW))).await;
    assert_eq!(size(&cached.body), (500, 750));
    assert_eq!(cached.headers["content-type"], "image/jpeg");

    // DIFF-134：用户选的封面，键与刮削到的不同；文件丢失后同样能补回来。
    assert_eq!(key(NEW), format!("user-{}", artwork::keys::digest(NEW)));
    let update = "UPDATE movies SET cover_remote=";
    let update = format!("{update}'{NEW}', cover_local='{}' WHERE id=1", key(NEW));
    fixture.write(&update);
    let name = format!("covers/{}.jpg", key(NEW));
    std::fs::remove_file(fixture.data(&name)).unwrap();
    assert_eq!(size(&app.get("/api/cover/1").await.body), (500, 750));
    assert!(fixture.data(&name).exists());
}

#[tokio::test]
async fn json_sent_as_text_changes_no_cover() {
    let fixture = Fixture::new().await;
    let app = fixture.mount().await;
    let request = Request::post("/api/movies/1/cover").header(header::CONTENT_TYPE, "text/plain");
    let body = Body::from(json!({ "url": NEW }).to_string());
    assert_eq!(app.send(request.body(body).unwrap()).await.status, 422);
    assert!(fixture.world.storaged().commands().is_empty());
}

// DIFF-080：下载失败时报错，不改数据库，也不留下文件。
#[tokio::test]
async fn a_failed_download_keeps_the_old_cover() {
    let fixture = Fixture::new().await;
    let old = fixture.put("covers/00000000000000aa.jpg", b"old cover", 0);
    let html = "https://image.tmdb.org/t/p/page.jpg";
    fixture
        .upstream
        .page(html, 200, "text/html", b"<html>".to_vec());
    let broken = "https://image.tmdb.org/t/p/broken.jpg";
    fixture.upstream.image(broken, b"not a picture".to_vec());
    let app = fixture.mount().await;
    for url in [NEW, html, broken, "https://evil.example/x.jpg", "x"] {
        let reply = app.post("/api/movies/1/cover", json!({ "url": url })).await;
        assert_eq!(reply.status, 400, "{url}: {}", reply.text());
        assert!(!reply.json()["detail"].as_str().unwrap().is_empty());
        let body = folder(&fixture, "Show", url);
        assert_eq!(
            app.post("/api/folder/cover", body).await.status,
            400,
            "{url}"
        );
    }
    assert!(fixture.world.storaged().commands().is_empty());
    assert_eq!(std::fs::read(old).unwrap(), b"old cover");
    assert_eq!(listing(&fixture.data("covers")), ["00000000000000aa.jpg"]);
}

#[tokio::test]
async fn an_upload_keeps_its_size_and_clears_the_address() {
    let fixture = Fixture::new().await;
    let app = fixture.mount().await;
    let raw = picture(900, 600, ImageFormat::WebP);
    let reply = upload(&app, 1, "file", &raw).await;
    let key = artwork::keys::digest(&raw);
    assert_eq!(reply.json(), json!({ "ok": true, "cover_local": key }));
    assert_eq!(
        fixture.world.storaged().args_of(SET_MOVIE),
        [json!({ "movie_id": 1, "cover_local": key, "cover_remote": null })]
    );
    let saved = std::fs::read(fixture.data(&format!("covers/{key}.jpg"))).unwrap();
    assert_eq!(size(&saved), (900, 600));
}

// DIFF-118：空文件返回 400，超过 32 MB 返回 413。
#[tokio::test]
async fn an_unusable_upload_is_explained() {
    let fixture = Fixture::new().await;
    let app = fixture.mount().await;
    assert_eq!(upload(&app, 1, "file", b"").await.status, 400);
    assert_eq!(upload(&app, 1, "file", b"<svg/>").await.status, 400);
    assert_eq!(upload(&app, 1, "other", b"x").await.status, 400);
    let dictionary = upload(&app, 1, "data", b"{}").await;
    assert_eq!(dictionary.status, 422);
    assert_eq!(
        dictionary.json()["detail"][0]["loc"],
        json!(["body", "data"])
    );
    let large = upload(&app, 1, "file", &vec![0; 33 * 1024 * 1024]).await;
    assert_eq!(large.status, 413);
    assert_eq!(large.json()["detail"], "图片不能超过 32 MB");
    assert_eq!(upload(&app, 99, "file", b"x").await.status, 404);
    assert!(listing(&fixture.data("covers")).is_empty());
}

#[tokio::test]
async fn a_folder_cover_and_backdrop_reach_only_the_chosen_folder() {
    let fixture = Fixture::new().await;
    fixture
        .upstream
        .image(NEW, picture(300, 450, ImageFormat::Jpeg));
    let app = fixture.mount().await;
    let library = fixture.library();
    let body = folder(&fixture, "Show", NEW);
    let reply = app.post("/api/folder/cover", body.clone()).await;
    assert_eq!(reply.json(), json!({ "ok": true }), "{}", reply.text());
    let mut wanted = json!({
        "media_root": library, "folder_levels": "Show",
        "cover_remote": NEW, "cover_local": key(NEW),
    });
    assert_eq!(
        fixture.world.storaged().args_of(SET_FOLDER),
        [wanted.take()]
    );

    // 背景图由浏览器直接加载，这里不下载。
    let before = fixture.upstream.hits();
    let reply = app.post("/api/folder/backdrop", body).await;
    assert_eq!(reply.json(), json!({ "ok": true }));
    assert_eq!(fixture.upstream.hits(), before);
    assert_eq!(
        fixture.world.storaged().args_of(SET_BACKDROP),
        [json!({ "media_root": library, "folder_levels": "Show", "fanart_local": NEW })]
    );
}

// DIFF-084 与 DIFF-030：目录不存在、为空或只有特殊集时先说明，不下载，不留文件。
// DIFF-085：目录名里的 `_` 不是通配符。
#[tokio::test]
async fn a_folder_without_a_movie_is_reported_before_downloading() {
    let fixture = Fixture::new().await;
    fixture
        .upstream
        .image(NEW, picture(300, 450, ImageFormat::Jpeg));
    let app = fixture.mount().await;
    for name in ["Missing", "Only", "Show/S1/sp", "S_", "S%1"] {
        for route in ["/api/folder/cover", "/api/folder/backdrop"] {
            let reply = app.post(route, folder(&fixture, name, NEW)).await;
            assert_eq!(reply.status, 404, "{route} {name}");
            let detail = "这个文件夹里没有可以更换图片的影片";
            assert_eq!(reply.json()["detail"], detail);
        }
    }
    assert_eq!(fixture.upstream.hits(), 0);
    assert!(fixture.world.storaged().commands().is_empty());
    assert!(listing(&fixture.data("covers")).is_empty());
}

#[tokio::test]
async fn the_library_must_be_known_and_enabled() {
    let fixture = Fixture::new().await;
    let app = fixture.mount().await;
    let off = fixture.media("Off");
    for (media_root, status) in [("", 400), ("/etc", 404), (off.to_str().unwrap(), 400)] {
        let body = json!({ "folder": "Show", "media_root": media_root, "url": NEW });
        for route in ["/api/folder/cover", "/api/folder/backdrop"] {
            let reply = app.post(route, body.clone()).await;
            assert_eq!(reply.status, status, "{route} {media_root}");
        }
    }
}

// DIFF-118
#[tokio::test]
async fn a_local_picture_must_be_registered_and_inside_the_library() {
    let fixture = Fixture::new().await;
    let raw = picture(1600, 900, ImageFormat::Png);
    let poster = fixture.media("Anime/Show/poster.jpg");
    std::fs::write(&poster, &raw).unwrap();
    std::fs::write(fixture.media("Anime/Show/other.jpg"), &raw).unwrap();
    let app = fixture.mount().await;
    for unregistered in ["Anime/Show/other.jpg", "Anime/Show/S1/../poster.jpg"] {
        let path = fixture.media(unregistered);
        let body = folder(&fixture, "Show", path.to_str().unwrap());
        assert_eq!(app.post("/api/folder/cover", body).await.status, 400);
    }

    let body = folder(&fixture, "Show", poster.to_str().unwrap());
    let reply = app.post("/api/folder/cover", body.clone()).await;
    assert_eq!(reply.status, 200, "{}", reply.text());
    let cover = &fixture.world.storaged().args_of(SET_FOLDER)[0];
    assert_eq!(cover["cover_remote"], "");
    assert_eq!(
        app.post("/api/folder/backdrop", body.clone()).await.status,
        200
    );
    let backdrop = &fixture.world.storaged().args_of(SET_BACKDROP)[0];
    for (key, width) in [
        (&cover["cover_local"], 500),
        (&backdrop["fanart_local"], 1600),
    ] {
        let uri = format!("/api/cached-cover/{}", key.as_str().unwrap());
        assert_eq!(size(&app.get(&uri).await.body).0, width);
    }

    // 登记过的路径后来变成指向库外的链接。
    let outside = fixture.world.dir().join("secret.jpg");
    std::fs::write(&outside, &raw).unwrap();
    std::fs::remove_file(&poster).unwrap();
    std::os::unix::fs::symlink(&outside, &poster).unwrap();
    assert_eq!(app.post("/api/folder/cover", body).await.status, 400);
}

#[tokio::test]
async fn a_movie_deleted_during_the_download_is_reported() {
    let fixture = Fixture::new().await;
    fixture
        .upstream
        .image(NEW, picture(300, 450, ImageFormat::Jpeg));
    fixture.world.storaged().reject(SET_MOVIE, 404, "not_found");
    let app = fixture.mount().await;
    let reply = app.post("/api/movies/1/cover", json!({ "url": NEW })).await;
    assert_eq!(reply.status, 404);
    fixture.world.storaged().set_down(true);
    let reply = app.post("/api/movies/1/cover", json!({ "url": NEW })).await;
    assert_eq!(reply.status, 503);
}

#[tokio::test]
async fn other_modules_fetch_a_picture_once_and_get_its_path() {
    let fixture = Fixture::new().await;
    fixture
        .upstream
        .image(NEW, picture(1280, 720, ImageFormat::Jpeg));
    *fixture.upstream.delay.lock().unwrap() = std::time::Duration::from_millis(50);
    let app = fixture.mount().await;
    let still = json!({ "kind": "still", "url": NEW });
    let fetch = || app.post("/internal/artwork/fetch", still.clone());
    let (first, second) = tokio::join!(fetch(), fetch());
    let key = artwork::keys::digest(NEW);
    let path = fixture.data(&format!("stills/{key}.jpg"));
    let expected = json!({ "key": key, "path": path.to_str().unwrap() });
    assert_eq!(first.json(), expected);
    assert_eq!(second.json(), expected);
    assert_eq!(fetch().await.json(), expected);
    assert_eq!(fixture.upstream.hits(), 1);
    assert_eq!(size(&std::fs::read(path).unwrap()), (300, 168));

    let refused = [
        (
            json!({ "kind": "poster", "url": NEW }),
            400,
            "invalid_arguments",
        ),
        (
            json!({ "kind": "cover", "url": "https://evil.example/" }),
            403,
            "url_not_allowed",
        ),
        (
            json!({ "kind": "cover", "url": "https://bgm.tv/none" }),
            502,
            "download_failed",
        ),
    ];
    for (body, status, code) in refused {
        let reply = app.post("/internal/artwork/fetch", body).await;
        assert_eq!(
            (reply.status.as_u16(), &reply.json()["code"]),
            (status, &json!(code))
        );
    }
}

#[tokio::test]
async fn other_modules_change_a_folder_cover() {
    let fixture = Fixture::new().await;
    fixture
        .upstream
        .image(NEW, picture(300, 450, ImageFormat::Jpeg));
    let storaged = fixture.world.storaged();
    storaged.respond(SET_FOLDER, json!({ "updated": 1 }));
    let app = fixture.mount().await;
    let change = |folder: &str, url: &str| {
        let library = fixture.library();
        let body = json!({ "media_root": library, "folder_levels": folder, "url": url });
        app.post("/internal/artwork/folder-cover", body)
    };
    let reply = change("Show", NEW).await;
    assert_eq!(
        reply.json(),
        json!({ "updated": 1, "cover_local": key(NEW) })
    );
    let reply = change("Only", NEW).await;
    assert_eq!(
        (reply.status.as_u16(), &reply.json()["code"]),
        (404, &json!("no_target"))
    );
}
