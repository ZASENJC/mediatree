//! 读取图片、截图与续播画面。

#[path = "support/mod.rs"]
mod support;

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::Request;
use image::ImageFormat;
use sdk::testkit::eventually;
use sdk::{EventType, AUTH_HEADER};
use serde_json::json;
use support::{listing, picture, size, video, Fixture};

const OLD: &str = "https://image.tmdb.org/t/p/old.jpg";

#[tokio::test]
async fn a_cover_falls_back_from_cache_to_file_to_address_to_video() {
    let fixture = Fixture::new().await;
    let app = fixture.mount().await;
    // 影片 1：缓存优先，其次是远程地址，原样转发。
    let small = picture(40, 60, ImageFormat::Jpeg);
    let cached = fixture.put("covers/00000000000000aa.jpg", &small, 0);
    fixture
        .upstream
        .page(OLD, 200, "image/webp", b"as is".to_vec());
    let reply = app.get("/api/cover/1").await;
    assert_eq!(reply.body, small);
    assert_eq!(reply.headers["cache-control"], "no-store");
    std::fs::remove_file(cached).unwrap();
    let reply = app.get("/api/cover/1").await;
    assert_eq!(
        (&reply.body[..], &reply.headers["content-type"]),
        (&b"as is"[..], &"image/webp".parse().unwrap())
    );
    assert_eq!(reply.headers["cache-control"], "no-store");
    let sent = fixture.upstream.requests.lock().unwrap()[0].headers.clone();
    assert!(sent.contains(&(
        "Referer".to_owned(),
        "https://www.javdatabase.com".to_owned()
    )));

    // 影片 2：封面是媒体库里的文件。
    std::fs::write(fixture.media("Anime/Show/poster.jpg"), b"local poster").unwrap();
    let reply = app.get("/api/cover/2").await;
    assert_eq!(&reply.body[..], b"local poster");

    // 影片 5：什么都没有，截取第 1 秒。
    let reply = app.get("/api/cover/5").await;
    assert_eq!(
        (reply.status.as_u16(), reply.text()),
        (404, "No cover available")
    );
    let path = fixture.media("Anime/S_1/one.mkv");
    video(&path, 3);
    let reply = app.get("/api/cover/5").await;
    assert_eq!(size(&reply.body), (480, 270));
    let key = artwork::keys::video_cover(path.to_str().unwrap());
    assert_eq!(listing(&fixture.data("stills")), [format!("{key}.jpg")]);
}

#[tokio::test]
async fn a_file_outside_the_allowed_folders_is_never_sent() {
    let fixture = Fixture::new().await;
    let secret = fixture.world.dir().join("secret.jpg");
    std::fs::write(&secret, b"secret").unwrap();
    let poster = fixture.media("Anime/Show/poster.jpg");
    std::os::unix::fs::symlink(&secret, &poster).unwrap();
    let app = fixture.mount().await;
    assert_eq!(app.get("/api/cover/2").await.status, 404);

    std::fs::create_dir_all(fixture.data("covers")).unwrap();
    std::os::unix::fs::symlink(&secret, fixture.data("covers/link.jpg")).unwrap();
    fixture.put("secret.jpg", b"secret", 0);
    for key in [
        "link",
        "..%2Fsecret",
        "%2e%2e%2fsecret",
        "..%5Csecret",
        "%00",
        "..",
        "x%00",
    ] {
        let reply = app.get(&format!("/api/cached-cover/{key}")).await;
        assert_eq!(reply.status, 404, "{key}");
    }
}

#[tokio::test]
async fn a_still_is_taken_from_the_video_once() {
    let fixture = Fixture::new().await;
    video(&fixture.media("Anime/Show/S1/e1.mkv"), 35);
    let app = fixture.mount().await;
    let get = || app.get("/api/episode-still/2");
    let (first, second) = tokio::join!(get(), get());
    assert_eq!(size(&first.body), (480, 270));
    assert_eq!(first.body, second.body);
    assert!(!first.headers.contains_key("cache-control"));
    assert_eq!(listing(&fixture.data("stills")).len(), 1);

    let beside = fixture.media("Anime/Show/S1/e1.thumb.png");
    std::fs::write(beside, b"local still").unwrap();
    let reply = get().await;
    assert_eq!(&reply.body[..], b"local still");
    assert_eq!(reply.headers["content-type"], "image/png");
}

// DIFF-118：负的序号返回 404，不取末尾的图。
#[tokio::test]
async fn thumbnails_come_only_from_known_sites() {
    let fixture = Fixture::new().await;
    let first = "https://www.javdatabase.com/1.jpg";
    fixture.upstream.image(first, b"thumbnail".to_vec());
    let app = fixture.mount().await;
    assert_eq!(&app.get("/api/thumbnail/1/0").await.body[..], b"thumbnail");
    for (uri, status) in [
        ("1/1", 404),
        ("1/2", 404),
        ("1/-1", 404),
        ("99/0", 404),
        ("1/x", 422),
    ] {
        assert_eq!(
            app.get(&format!("/api/thumbnail/{uri}")).await.status,
            status,
            "{uri}"
        );
    }
    assert_eq!(fixture.upstream.hits(), 1);
}

#[tokio::test]
async fn a_resume_snapshot_follows_the_latest_position_until_reset() {
    let fixture = Fixture::new().await;
    video(&fixture.media("Anime/Film/film.mkv"), 100);
    let app = fixture.mount().await;
    let saved = |movie_id: i64, position: f64, played: bool| {
        let data = json!({ "movie_id": movie_id, "position": position, "played": played });
        let kind = EventType::PlaybackProgressSaved;
        fixture.world.host().emit(kind, "library:x", data)
    };
    assert_eq!(app.get("/api/continue-cover/1").await.status, 404);
    // 剧集不用续播截图。
    saved(2, 70.0, false);
    for position in [65.0, 70.0, 75.0] {
        saved(1, position, false);
    }
    let folder = fixture.data("stills/continue");
    eventually("the snapshot exists", || listing(&folder).len() == 1).await;
    let reply = app.get("/api/continue-cover/1").await;
    assert_eq!(size(&reply.body), (640, 360));
    assert_eq!(reply.headers["cache-control"], "no-store");
    assert_eq!(app.get("/api/continue-cover/2").await.status, 404);

    let reply = app.post("/api/continue-cover-reset/1", json!({})).await;
    assert_eq!(reply.json(), json!({ "ok": true }));
    assert!(listing(&folder).is_empty());
    assert_eq!(
        app.post("/api/continue-cover-reset/99", json!({}))
            .await
            .status,
        200
    );

    // 刚收到位置就重置，不会再冒出截图。
    let last = saved(1, 80.0, false);
    let committed = || {
        fixture
            .world
            .host()
            .committed(EventType::PlaybackProgressSaved)
    };
    eventually("the event is committed", || committed() == last).await;
    app.post("/api/continue-cover-reset/1", json!({})).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(listing(&folder).is_empty());
}

// DIFF-010：截图卡住时，其他请求照常响应；没有 ffmpeg 时返回 404。
#[tokio::test]
async fn a_stuck_or_missing_ffmpeg_does_not_hold_up_the_module() {
    let mut fixture = Fixture::new().await;
    for movie in ["S_1/one.mkv", "Film/film.mkv"] {
        std::fs::write(fixture.media("Anime").join(movie), b"video").unwrap();
    }
    fixture.put("covers/0123456789abcdef.jpg", b"cover", 0);
    let programs = fixture.world.dir().join("bin");
    std::fs::create_dir(&programs).unwrap();
    fixture.world = fixture.world.with_env("PATH", &programs);

    let mut missing = fixture.world.spawn(env!("CARGO_BIN_EXE_mod-artwork"), 1);
    missing.wait_ready().await;
    assert_eq!(missing.get("/api/cover/5").await.status, 404);
    assert_eq!(missing.get("/api/episode-still/5").await.status, 404);

    let fake = programs.join("ffmpeg");
    std::fs::write(&fake, "#!/bin/sh\nexec /bin/sleep 60\n").unwrap();
    let executable = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(&fake, executable).unwrap();
    let start = Instant::now();
    let patient = missing
        .client()
        .clone()
        .with_timeout(Duration::from_secs(40));
    let request = Request::get("/api/cover/5")
        .header(AUTH_HEADER, "app")
        .body(Body::empty());
    let stuck = patient.send(request.unwrap());
    let quick = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let reply = missing.get("/api/cached-cover/0123456789abcdef").await;
        (reply.status, start.elapsed())
    };
    let (stuck, (status, elapsed)) = tokio::join!(stuck, quick);
    assert_eq!(status, 200);
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
    assert_eq!(stuck.unwrap().status(), 404);
    let waited = start.elapsed().as_secs();
    assert!((19..30).contains(&waited), "{waited}");
    assert!(listing(&fixture.data("stills")).is_empty());
}

/// 只恢复了数据库：封面与剧照都登记过，文件一张也没有。
fn only_the_database(fixture: &Fixture, movies: i64) -> Vec<String> {
    let (connection, _) = mt_store::open_and_migrate(&fixture.database()).unwrap();
    let library = fixture.library();
    let mut sql = String::new();
    let urls = (0..movies).map(|number| {
        let url = format!("https://image.tmdb.org/t/p/{number}.jpg");
        let (id, key) = (100 + number, artwork::keys::digest(&url));
        let still = fixture.data(&format!("stills/{key}.jpg"));
        sql.push_str(&format!(
            "INSERT INTO movies (id, path, code, title, folder_levels, media_root, content_role,
                                 cover_local, cover_remote, episode_still, episode_still_local)
             VALUES ({id}, '{library}/x/{id}.mkv', '{id}', '{id}', 'x', '{library}', 'main',
                     '{key}', '{url}', '{url}', '{still}');",
            still = still.display(),
        ));
        url
    });
    let urls = urls.collect();
    connection.execute_batch(&sql).unwrap();
    urls
}

// DIFF-105：封面文件丢失时，把现取的图片处理后存回原来的键，数据库不变。
#[tokio::test]
async fn a_lost_picture_is_downloaded_once_and_put_back() {
    let fixture = Fixture::new().await;
    let urls = only_the_database(&fixture, 1);
    let original = picture(1000, 1500, ImageFormat::Png);
    fixture.upstream.page(&urls[0], 200, "image/png", original);
    *fixture.upstream.delay.lock().unwrap() = Duration::from_millis(50);
    let app = fixture.mount().await;
    let get = || app.get("/api/cover/100");
    let (first, second) = tokio::join!(get(), get());
    for reply in [first, second, get().await] {
        assert_eq!(size(&reply.body), (500, 750));
        assert_eq!(reply.headers["content-type"], "image/jpeg");
        assert_eq!(reply.headers["cache-control"], "no-store");
    }
    assert_eq!(fixture.upstream.hits(), 1);
    let names = [format!("{}.jpg", artwork::keys::digest(&urls[0]))];
    assert_eq!(listing(&fixture.data("covers")), names);

    let still = app.get("/api/episode-still/100").await;
    assert_eq!(size(&still.body), (300, 450));
    assert_eq!(app.get("/api/episode-still/100").await.body, still.body);
    assert_eq!(fixture.upstream.hits(), 2);
    assert_eq!(listing(&fixture.data("stills")), names);
    assert!(fixture.world.storaged().commands().is_empty());
}

// DIFF-105：键不是由来源网址算出来的（例如用户上传的封面），照旧只转发。
#[tokio::test]
async fn a_lost_upload_is_not_replaced_by_the_remote_picture() {
    let fixture = Fixture::new().await;
    fixture.upstream.image(OLD, b"as is".to_vec());
    let app = fixture.mount().await;
    for _ in 0..2 {
        assert_eq!(&app.get("/api/cover/1").await.body[..], b"as is");
    }
    assert_eq!(fixture.upstream.hits(), 2);
    assert!(listing(&fixture.data("covers")).is_empty());
}

// DIFF-105：同时下载的数量有上限；失败过的地址一分钟内不再请求。
#[tokio::test]
async fn a_page_of_lost_covers_neither_floods_nor_hammers_the_site() {
    let fixture = Fixture::new().await;
    let urls = only_the_database(&fixture, 30);
    for url in &urls[..20] {
        fixture
            .upstream
            .image(url, picture(60, 90, ImageFormat::Jpeg));
    }
    *fixture.upstream.delay.lock().unwrap() = Duration::from_millis(50);
    let app = Arc::new(fixture.mount().await);
    for _ in 0..2 {
        let page: Vec<_> = (100..130)
            .map(|id| {
                let app = Arc::clone(&app);
                tokio::spawn(async move { app.get(&format!("/api/cover/{id}")).await.status })
            })
            .collect();
        for (number, status) in page.into_iter().enumerate() {
            let expected = if number < 20 { 200 } else { 404 };
            assert_eq!(status.await.unwrap(), expected, "{number}");
        }
    }
    assert_eq!(fixture.upstream.hits(), 30);
    let most = fixture.upstream.most.load(Ordering::Relaxed);
    assert!((2..=6).contains(&most), "{most}");
}

// DIFF-105：存不了盘时，图片照样返回。
#[tokio::test]
async fn a_lost_cover_is_shown_even_when_it_cannot_be_saved() {
    let fixture = Fixture::new().await;
    let urls = only_the_database(&fixture, 1);
    fixture
        .upstream
        .image(&urls[0], picture(1000, 1500, ImageFormat::Jpeg));
    let app = fixture.mount().await;
    // 目录的位置被一个文件占住。
    let covers = fixture.data("covers");
    let _ = std::fs::remove_dir_all(&covers);
    std::fs::create_dir_all(covers.parent().unwrap()).unwrap();
    std::fs::write(&covers, b"").unwrap();
    let reply = app.get("/api/cover/100").await;
    assert_eq!(size(&reply.body), (500, 750));
    assert_eq!(reply.headers["content-type"], "image/jpeg");
}

// DIFF-140：启用中的插件声明的网站可以取图，停用后不再联网。
#[tokio::test]
async fn a_plugins_site_supplies_pictures_while_the_plugin_is_enabled() {
    let fixture = Fixture::new().await;
    let site = "https://covers.example";
    let (cover, still) = (format!("{site}/cover.jpg"), format!("{site}/still.jpg"));
    let (connection, _) = mt_store::open_and_migrate(&fixture.database()).unwrap();
    let sql = "UPDATE movies SET cover_remote = ?1, episode_still = ?2,
                                 javdb_thumbnails = json_array(?2) WHERE id = 5";
    connection.execute(sql, [&cover, &still]).unwrap();
    for url in [&cover, &still] {
        let picture = picture(60, 90, ImageFormat::Jpeg);
        fixture.upstream.image(url, picture);
    }
    let app = fixture.mount().await;
    let pages = ["cover/5", "episode-still/5", "thumbnail/5/0"].map(|it| format!("/api/{it}"));
    let statuses = || async {
        let mut statuses = Vec::new();
        for page in &pages {
            statuses.push(app.get(page).await.status.as_u16());
        }
        let wanted = json!({ "kind": "cover", "url": format!("{site}/new.jpg") });
        let stored = app.post("/internal/artwork/fetch", wanted).await;
        statuses.push(stored.status.as_u16());
        statuses
    };
    let settle = |expected: [u16; 4]| {
        let statuses = &statuses;
        async move {
            for _ in 0..500 {
                if statuses().await == expected {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("{:?}, not {expected:?}", statuses().await);
        }
    };
    settle([404, 404, 404, 403]).await;
    assert_eq!(fixture.upstream.hits(), 0);

    // 刚才被拒绝过的地址不用等一分钟；写错的条目不影响其他插件。
    fixture.upstream.image(
        &format!("{site}/new.jpg"),
        picture(60, 90, ImageFormat::Png),
    );
    let host = fixture.world.host();
    let allow = |hosts: serde_json::Value| host.set_config("plugin_image_hosts", hosts);
    allow(json!(["https://wrong", "covers.example"]));
    settle([200, 200, 200, 200]).await;
    for hop in fixture.upstream.requests.lock().unwrap().iter() {
        assert_eq!(hop.source, mt_net::Source::ThirdParty);
        assert!(hop.headers.iter().all(|(name, _)| name != "Referer"));
    }

    // 停用之后不再联网，已经下载的封面还在。
    allow(json!([]));
    settle([404, 404, 404, 200]).await;
    let hits = fixture.upstream.hits();
    settle([404, 404, 404, 200]).await;
    assert_eq!(fixture.upstream.hits(), hits);
}
