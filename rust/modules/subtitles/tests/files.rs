//! 真实 ffmpeg 与磁盘：图形和旧格式字幕、超大文件、字体上传。会改动媒体目录，与金标测试分开。

#[path = "../../media-probe/tests/support/mod.rs"]
mod support;

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use axum::body::Body;
use axum::http::{header, Method, Request};
use bytes::Bytes;
use sdk::testkit::{eventually, Reply, TestApp, TestWorld};
use serde_json::{json, Value};
use subtitles::Subtitles;
use support::{golden, linked_worlds, run, workspace, world};

const MODULE: &str = "subtitles";

async fn mount(world: &TestWorld) -> TestApp<Subtitles> {
    world
        .mount(|platform| Subtitles::new(platform).unwrap())
        .await
}

/// 影片 1 的目录，只有一部影片。
fn folder() -> PathBuf {
    workspace().join("fixtures/media/Anime/Movie [tmdbid=603]")
}

#[tokio::test]
async fn formats_that_need_ffmpeg_or_are_too_large() {
    let world = world(MODULE).await;
    let app = mount(&world).await;
    let subtitle = |ext: &str| folder().join(format!("Movie [tmdbid=603].{ext}"));

    // MicroDVD，按 GBK 保存；ffmpeg 至少要看到三行才认得。
    let micro_dvd = |first: &str| {
        let text = format!("{{0}}{{25}}{first}\r\n{{50}}{{75}}第二行\r\n{{100}}{{125}}第三行\r\n");
        fs::write(subtitle("sub"), encoding_rs::GBK.encode(&text).0).unwrap();
    };
    micro_dvd("简体中文的旧格式字幕");
    let tracks = app.get("/api/subtitle-tracks/1").await.json();
    assert_eq!(tracks[0]["web_supported"], false);
    let converted = app.get("/api/subtitle/1/1000").await;
    assert_eq!(converted.status, 200);
    assert!(converted.text().starts_with("WEBVTT\n\n00:00.000 --> "));
    assert!(converted.text().contains("\n简体中文的旧格式字幕\n"));

    // 内容改变后不用旧结果。
    micro_dvd("修改之后的字幕内容");
    let changed = app.get("/api/subtitle/1/1000").await;
    assert!(changed.text().contains("\n修改之后的字幕内容\n"));

    // 无法转换的图形字幕与空文件。
    for content in [&b"\0\0\x01\xba not a subtitle"[..], b""] {
        fs::write(subtitle("sub"), content).unwrap();
        assert_eq!(app.get("/api/subtitle/1/1000").await.status, 404);
    }
    fs::remove_file(subtitle("sub")).unwrap();
}

/// 内嵌字体的 ASS，约 40 MB。
fn with_embedded_font() -> String {
    let font = "A".repeat(80) + "\r\n";
    [
        "\u{feff}[Script Info]\r\nScriptType: v4.00+\r\n\r\n",
        "[V4+ Styles]\r\nFormat: Name, Fontname, Fontsize\r\nStyle: Default,Sample,20\r\n\r\n",
        "[Fonts]\r\nfontname: sample_0.ttf\r\n",
        &font.repeat(500_000),
        "\r\n[Events]\r\nFormat: Layer, Start, End, Style, Text\r\n",
        "Dialogue: 0,0:00:00.10,0:00:01.90,Default,内嵌字体的字幕\r\n",
    ]
    .concat()
}

// DIFF-112
#[tokio::test]
async fn subtitles_with_embedded_fonts_are_shown_up_to_a_limit() {
    let world = world(MODULE).await;
    let app = mount(&world).await;
    let folder = workspace().join("fixtures/media/Edge Cases/单视频目录");
    let (path, video) = (folder.join("单视频.chs.ass"), folder.join("单视频.mkv"));
    let subtitle = with_embedded_font();
    fs::write(&path, &subtitle).unwrap();
    let external = app.get("/api/subtitle/11/1000").await;
    assert_eq!(external.status, 200);
    let expected = subtitle.replace("\r\n", "\n");
    assert!(external.text() == expected.trim_start_matches('\u{feff}'));

    // 同一字幕封装进视频。ffmpeg 没有名为 ssa 的封装格式，`ssa` 也按 ass 取出。
    let (video, muxed) = (video.to_str().unwrap(), folder.join("muxed.mkv"));
    let inputs = ["-v", "error", "-i", video, "-i", path.to_str().unwrap()];
    let output = [
        "-map",
        "0:v",
        "-map",
        "1",
        "-c",
        "copy",
        muxed.to_str().unwrap(),
    ];
    run("ffmpeg", &[&inputs[..], &output[..]].concat());
    fs::rename(&muxed, video).unwrap();
    let probe = json!({ "duration": 2.0, "streams": [
        { "index": 0, "codec_type": "video", "codec_name": "h264" },
        { "index": 1, "codec_type": "subtitle", "codec_name": "ssa" },
    ]});
    let probe = axum::routing::get(|| async move { sdk::web::json(&probe) });
    let router = axum::Router::new().route("/internal/media-probe/movies/{id}", probe);
    world.host().provide("media.probe@1", router);
    let embedded = app.get("/api/subtitle/11/1").await;
    assert_eq!(embedded.status, 200);
    assert!(embedded.body.len() > 40_000_000);
    assert!(embedded.text().contains("内嵌字体的字幕"));

    // 超过上限：说明原因，仍可下载。
    let too_large = 128 * 1024 * 1024 + 1;
    let file = fs::File::options().write(true).open(&path).unwrap();
    file.set_len(too_large).unwrap();
    let refused = app.get("/api/subtitle/11/1000").await;
    assert_eq!(refused.status, 413);
    let detail = "字幕超过 128 MB，无法在网页中显示，请用外部播放器观看";
    assert_eq!(refused.json(), json!({ "detail": detail }));
    let raw = app.get("/api/subtitle-file/11/1000/a.ass").await;
    assert_eq!(raw.body.len() as u64, too_large);
    // 列表里还有，文件已经删除。
    fs::remove_file(&path).unwrap();
    for route in ["subtitle/11/1000", "subtitle-file/11/1000/a.ass"] {
        assert_eq!(app.get(&format!("/api/{route}")).await.status, 404);
    }
}

// DIFF-112
#[tokio::test]
async fn disabled_libraries_and_linked_folders_still_have_subtitles() {
    for world in linked_worlds(MODULE).await {
        let app = mount(&world).await;
        let tracks = app.get("/api/subtitle-tracks/5").await.json();
        assert_eq!(tracks[0]["index"], 1000);
        for route in ["subtitle/5/1000", "subtitle-file/5/1000/a.srt"] {
            assert_eq!(app.get(&format!("/api/{route}")).await.status, 200);
        }
    }
}

const TTF: &[u8] = include_bytes!("fixtures/typographic.ttf");
const CHINESE: &[u8] = include_bytes!("fixtures/chinese.ttf");

fn form(disposition: &str, content: Body) -> Request<Body> {
    use futures_util::StreamExt as _;
    let head = format!("--x\r\nContent-Disposition: form-data; {disposition}\r\n\r\n");
    let head = futures_util::stream::iter([Ok(Bytes::from(head))]);
    let tail = futures_util::stream::iter([Ok(Bytes::from_static(b"\r\n--x--\r\n"))]);
    let body = head.chain(content.into_data_stream()).chain(tail);
    Request::post("/api/subtitle-fonts/upload")
        .header(header::CONTENT_TYPE, "multipart/form-data; boundary=x")
        .body(Body::from_stream(body))
        .unwrap()
}

async fn upload(app: &TestApp<Subtitles>, name: &str, content: impl Into<Body>) -> Reply {
    let disposition = format!("name=\"file\"; filename=\"{name}\"");
    app.send(form(&disposition, content.into())).await
}

/// 上传的字体：名字、族名、大小、是否默认。
async fn uploaded(app: &TestApp<Subtitles>) -> Vec<Value> {
    let fonts = app.get("/api/subtitle-fonts").await.json();
    let fonts = fonts["fonts"].as_array().unwrap().iter();
    let uploaded = fonts.filter(|font| font["source"] == "uploaded");
    let row = |f: &Value| json!([f["name"], f["family"], f["size"], f["default"]]);
    uploaded.map(row).collect()
}

fn stored(world: &TestWorld) -> Vec<String> {
    let entries = fs::read_dir(world.dir().join("data/fonts"));
    let names = entries.into_iter().flatten();
    let mut names: Vec<_> = names
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// DIFF-016。
#[tokio::test]
async fn fonts_keep_their_name_and_replace_older_uploads() {
    let world = world(MODULE).await;
    let app = mount(&world).await;
    assert_eq!(uploaded(&app).await, Vec::<Value>::new());
    let reply = upload(&app, "../字体/我的 字体.TTF", TTF).await;
    let saved = "{\"ok\":true,\"name\":\"我的 字体.TTF\",\"family\":\"Sample Han\"}";
    assert_eq!((reply.status.as_u16(), reply.text()), (200, saved));
    let reply = upload(&app, "我的 字体.TTF", CHINESE).await;
    assert_eq!(reply.json()["family"], "示例黑体");
    // 族名是黑体，因此成为默认字体。
    let expected = json!(["我的 字体.TTF", "示例黑体", CHINESE.len(), true]);
    assert_eq!(uploaded(&app).await, [expected]);

    let uri = "/api/subtitle-fonts/%E6%88%91%E7%9A%84%20%E5%AD%97%E4%BD%93.TTF";
    for uri in [uri, "/api/subtitle-fonts/default"] {
        let font = app.get(uri).await;
        assert_eq!(font.body, CHINESE);
        assert_eq!(font.headers[header::CONTENT_TYPE], "font/ttf");
        assert_eq!(font.headers[header::CACHE_CONTROL], "public, max-age=86400");
        let head = app.request(Method::HEAD, uri, None).await;
        assert!(head.body.is_empty());
        assert_eq!(head.headers[header::ETAG], font.headers[header::ETAG]);
        let length = CHINESE.len().to_string();
        assert_eq!(head.headers[header::CONTENT_LENGTH], length);
    }
    let delete = |uri| app.request(Method::DELETE, uri, None);
    assert_eq!(delete(uri).await.json(), json!({ "ok": true }));
    assert_eq!(delete(uri).await.status, 404);
    assert_eq!(app.get(uri).await.status, 404);
}

/// DIFF-048：空名、未知的系统字体和不属于字体目录的名字都是 404，不是 500；
/// DIFF-054：DELETE 也一样，并且不会删掉路径末段的同名字体。
#[tokio::test]
async fn names_that_are_not_fonts_are_not_found() {
    let world = world(MODULE).await;
    let app = mount(&world).await;
    upload(&app, "a.ttf", TTF).await;
    for name in [
        "",
        "system/",
        "system/NoSuchFont.ttc",
        "%FF.ttf",
        "..",
        "..%2F..%2Fmediatree.db",
    ] {
        let uri = format!("/api/subtitle-fonts/{name}");
        for method in [Method::GET, Method::HEAD, Method::DELETE] {
            let reply = app.request(method.clone(), &uri, None).await;
            assert_eq!(reply.status, 404, "{method} {name:?}");
        }
    }
    for name in ["x%2Fa.ttf", "x/a.ttf", "system/a.ttf", "..%2Ffonts%2Fa.ttf"] {
        let uri = format!("/api/subtitle-fonts/{name}");
        let reply = app.request(Method::DELETE, &uri, None).await;
        assert_eq!(reply.json(), json!({ "detail": "Not Found" }), "{name}");
    }
    assert_eq!(stored(&world), ["a.ttf"]);
}

#[tokio::test]
async fn upload_and_delete_match_the_golden() {
    let world = world(MODULE).await;
    let app = mount(&world).await;
    let golden = golden("font_management.json")["upload"].take();
    let rules = &golden["route_validation"];
    let mut names = Vec::new();
    for suffix in rules["allowed_suffixes"].as_array().unwrap() {
        let name = format!("a{}", suffix.as_str().unwrap());
        assert_eq!(upload(&app, &name, TTF).await.json()["name"], name);
        names.push(name);
    }
    // DIFF-112：按名字排列，Python 是目录里的次序。
    names.sort();
    let listed: Vec<_> = uploaded(&app).await.iter().map(|f| f[0].clone()).collect();
    assert_eq!(listed, names);
    let refused = upload(&app, "a.zip", TTF).await;
    assert_eq!(refused.status.as_u16(), rules["error_status"]);
    assert_eq!(refused.json(), json!({ "detail": rules["error_detail"] }));

    // DIFF-016：Python 的接口存成临时文件名，这里与它的 `install_font` 一样保留原名；
    // 按原名删除因此能成功。内容读不出族名时用文件名。
    let case = &golden["original_name_case"];
    let name = case["source_name"].as_str().unwrap();
    let saved = upload(&app, name, &b"OTTO and nothing else"[..]).await;
    let expected = json!({ "ok": true, "name": case["installed_name"], "family": case["family"] });
    assert_eq!(saved.json(), expected);
    let uri = format!("/api/subtitle-fonts/{name}");
    assert_eq!(golden["delete_by_original_name_returns"], true);
    let deleted = app.request(Method::DELETE, &uri, None).await;
    assert_eq!(deleted.json(), json!({ "ok": true }));
    assert_eq!(app.get(&uri).await.status, 404);
}

/// DIFF-016、DIFF-112。
#[tokio::test]
async fn invalid_uploads_are_refused_and_leave_nothing() {
    let world = world(MODULE).await;
    let app = mount(&world).await;
    upload(&app, "keep.ttf", TTF).await;
    for (name, content, detail) in [
        (
            "a.jpg",
            TTF,
            "Only font files allowed (.ttf, .otf, .ttc, .woff, .woff2)",
        ),
        ("keep.ttf", b"<html></html>", "文件内容不是有效的字体"),
        ("keep.ttf", b"", "文件内容不是有效的字体"),
    ] {
        let reply = upload(&app, name, content).await;
        assert_eq!(reply.status, 400);
        assert_eq!(reply.json(), json!({ "detail": detail }));
    }
    let missing = json!({ "detail": [{
        "type": "missing", "loc": ["body", "file"], "msg": "Field required", "input": null,
    }]});
    for request in [
        form("name=\"other\"; filename=\"a.ttf\"", TTF.into()),
        Request::post("/api/subtitle-fonts/upload")
            .body(Body::empty())
            .unwrap(),
    ] {
        let reply = app.send(request).await;
        assert_eq!(
            (reply.status.as_u16(), reply.json()),
            (422, missing.clone())
        );
    }

    // 内容完整，但没有结尾的分隔行。
    let head = b"--x\r\nContent-Disposition: form-data; name=\"file\"; filename=\"b.ttf\"\r\n\r\n";
    let request = Request::post("/api/subtitle-fonts/upload")
        .header(header::CONTENT_TYPE, "multipart/form-data; boundary=x")
        .body(Body::from([head, TTF].concat()))
        .unwrap();
    let reply = app.send(request).await;
    assert_eq!(reply.status, 400);
    assert_eq!(reply.json(), json!({ "detail": "Invalid multipart data." }));
    assert_eq!(stored(&world), ["keep.ttf"]);

    // 超过上限。
    let chunk = Bytes::from([TTF, &[0; 1024 * 1024]].concat());
    let chunks = (0..130).map(move |_| Ok::<_, std::io::Error>(chunk.clone()));
    let body = Body::from_stream(futures_util::stream::iter(chunks));
    let reply = upload(&app, "keep.ttf", body).await;
    assert_eq!(reply.status, 413);
    assert_eq!(reply.json(), json!({ "detail": "字体文件不能超过 128 MB" }));

    // 传到一半断开。
    let start = futures_util::stream::iter([Ok::<_, std::io::Error>(Bytes::from_static(TTF))]);
    let stuck = futures_util::StreamExt::chain(start, futures_util::stream::pending());
    let sending = upload(&app, "keep.ttf", Body::from_stream(stuck));
    let sending = tokio::time::timeout(Duration::from_millis(300), sending);
    assert!(sending.await.is_err());
    eventually("the partial file is removed", || {
        stored(&world) == ["keep.ttf"]
    })
    .await;
    let kept = fs::read(world.dir().join("data/fonts/keep.ttf")).unwrap();
    assert_eq!(kept, TTF);
}
