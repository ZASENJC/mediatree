//! 对照语料与金标，内嵌字幕经过真实的 ffmpeg。

#[path = "../../media-probe/tests/support/mod.rs"]
mod support;

use std::collections::BTreeSet;
use std::fs;
use std::time::{Duration, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::Path;
use axum::http::{header, HeaderMap, HeaderValue, Request};
use axum::routing::get;
use axum::Router;
use sdk::testkit::{Reply, TestApp, TestWorld};
use serde_json::{json, Value};
use subtitles::Subtitles;
use support::{
    assert_contract, assert_row, assert_row_headers, corpus, fixtures, golden, matrix, sha256,
    workspace, world,
};

const MODULE: &str = "subtitles";

async fn mount(world: &TestWorld) -> TestApp<Subtitles> {
    world
        .mount(|platform| Subtitles::new(platform).unwrap())
        .await
}

/// 与 media-probe 的内部接口形状相同；夹具里的内嵌字幕都是第三条流。
fn provide_probe(world: &TestWorld) {
    let probe = |Path(id): Path<u32>| async move {
        let stream = |index: u32, kind: &str, codec: &str, language: Option<&str>| {
            json!({
                "index": index, "codec_type": kind, "codec_name": codec, "channels": 0,
                "language": language, "title": null,
            })
        };
        let mut streams = vec![
            stream(0, "video", "h264", None),
            stream(1, "audio", "aac", None),
        ];
        match id {
            4 => streams.push(stream(2, "subtitle", "ass", Some("jpn"))),
            20 => streams.push(stream(2, "subtitle", "ass", Some("chi"))),
            21 => streams.push(stream(2, "subtitle", "subrip", Some("eng"))),
            _ => {}
        }
        sdk::web::json(&json!({ "duration": 2.0, "streams": streams }))
    };
    let router = Router::new().route("/internal/media-probe/movies/{id}", get(probe));
    world.host().provide("media.probe@1", router);
}

fn asset(name: &str) -> Vec<u8> {
    fs::read(fixtures().join("http-corpus/assets").join(name)).unwrap()
}

/// 语料录制时数据目录里已有的两份字体，内容相同。
fn install_corpus_fonts(world: &TestWorld) {
    let dir = world.dir().join("data/fonts");
    fs::create_dir(&dir).unwrap();
    for name in ["CorpusDeleteMe.ttf", "SourceHanSansCN-Bold.ttf"] {
        fs::write(dir.join(name), asset("CorpusUpload.ttf")).unwrap();
    }
}

fn multipart(name: &str) -> (HeaderValue, Body) {
    let head = format!(
        "--corpus\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\n\r\n"
    );
    let body = [head.as_bytes(), &asset(name), b"\r\n--corpus--\r\n"].concat();
    let content_type = HeaderValue::from_static("multipart/form-data; boundary=corpus");
    (content_type, body.into())
}

/// 内嵌 SRT 的时间随 ffmpeg 版本差几毫秒：金标用 9.0.2 录制，7.x 会减去容器的起始时间。
/// 文字必须相同，时间允许差 10 毫秒。
fn assert_same_cues(actual: &str, recorded: &str) {
    let milliseconds = |time: &str| {
        let (minutes, seconds) = time.split_once(':').unwrap();
        let seconds: f64 = seconds.parse().unwrap();
        minutes.parse::<f64>().unwrap() * 60_000.0 + seconds * 1000.0
    };
    assert_eq!(actual.lines().count(), recorded.lines().count());
    for (actual, recorded) in actual.lines().zip(recorded.lines()) {
        let Some((start, end)) = recorded.split_once(" --> ") else {
            assert_eq!(actual, recorded);
            continue;
        };
        let times = actual.split_once(" --> ").unwrap();
        for (actual, recorded) in [(times.0, start), (times.1, end)] {
            let difference = milliseconds(actual) - milliseconds(recorded);
            assert!(difference.abs() <= 10.0, "{actual} {recorded}");
        }
    }
}

const EMBEDDED_SRT: &str =
    "WEBVTT\n\n00:00.100 --> 00:01.900\n[A4 fixture] embedded SRT subtitle\n";

#[tokio::test]
async fn replays_the_http_corpus() {
    let world = world(MODULE).await;
    provide_probe(&world);
    install_corpus_fonts(&world);
    let app = mount(&world).await;
    for case in corpus("subtitles") {
        let mut request = case.request();
        let asset = match case.id() {
            "subtitles.fonts.upload.normal" => Some("CorpusUpload.ttf"),
            "subtitles.fonts.upload.bad-suffix" => Some("CorpusUpload.jpg"),
            _ => None,
        };
        if let Some(asset) = asset {
            let (content_type, body) = multipart(asset);
            *request.body_mut() = body;
            request
                .headers_mut()
                .insert(header::CONTENT_TYPE, content_type);
        }
        let reply = app.send(request).await;
        match case.id() {
            // 系统字体因机器而异。
            "subtitles.fonts.list.normal" => {
                let fonts = reply.json()["fonts"].as_array().unwrap().clone();
                let uploaded = fonts.iter().filter(|font| font["source"] == "uploaded");
                let expected = |name: &str, default| {
                    json!({
                        "name": format!("{name}.ttf"), "size": 768, "family": name,
                        "source": "uploaded", "default": default,
                    })
                };
                let expected = [
                    expected("CorpusDeleteMe", false),
                    expected("SourceHanSansCN-Bold", true),
                ];
                assert_eq!(uploaded.cloned().collect::<Vec<_>>(), expected);
            }
            // DIFF-016：这份资源以 `00 01 02 03` 开头，不是字体。
            "subtitles.fonts.upload.normal" => {
                assert_eq!(reply.status, 400);
                assert_eq!(reply.json(), json!({ "detail": "文件内容不是有效的字体" }));
            }
            // DIFF-046：偶数长度的 GBK，Python 判成 UTF-16 而返回 404。
            "subtitles.subtitle.undecodable" => {
                assert_eq!(reply.status, 200);
                assert!(reply.text().contains("简体中文 GBK 外挂字幕"));
            }
            "subtitles.subtitle.embedded" | "subtitles.subtitle_content.embedded" => {
                assert_same_cues(reply.text(), EMBEDDED_SRT);
            }
            _ => {
                assert!(!case.differs(), "{}", case.id());
                case.assert_matches(&reply);
            }
        }
    }
}

#[test]
fn the_manifest_matches_the_route_contract() {
    assert_contract(include_str!("../module.json"));
}

#[tokio::test]
async fn replays_the_route_matrix() {
    let world = world(MODULE).await;
    provide_probe(&world);
    // 默认字体在录制的机器上是同名的系统字体，这里换成上传的样本。
    let fonts = world.dir().join("data/fonts");
    fs::create_dir(&fonts).unwrap();
    let sample = include_bytes!("fixtures/sample.ttc");
    fs::write(fonts.join("Hiragino Sans GB.ttc"), sample).unwrap();
    // `ETag` 与 `Last-Modified` 取自修改时间，录制时统一为 2020 年元旦。
    let directory = workspace().join("fixtures/media/Movies/2021/沙丘 Dune (2021)");
    let subtitle = fs::File::open(directory.join("沙丘 Dune (2021) - 2160p.chi.ass")).unwrap();
    let recorded_at = UNIX_EPOCH + Duration::from_secs(1_577_836_800);
    subtitle.set_modified(recorded_at).unwrap();

    let app = mount(&world).await;
    for mut row in matrix("subtitles") {
        let request = row["request"].as_str().unwrap().to_owned();
        let reply = app.get(&request).await;
        match request.as_str() {
            "/api/subtitle/21/2" | "/api/subtitle-content/21/2" => {
                assert_row_headers(&row, &reply);
                assert_same_cues(reply.text(), EMBEDDED_SRT);
            }
            // DIFF-046：Python 分别读成乱码和 404。
            "/api/subtitle/6/1001" | "/api/subtitle/5/1000" => {
                let cue = match request.ends_with("6/1001") {
                    true => "繁體中文 Big5 外掛字幕\n",
                    false => "简体中文 GBK 外挂字幕\n",
                };
                assert_eq!(reply.status, 200, "{request}");
                assert!(reply.text().contains(cue), "{request}");
                let content_type = header(&reply.headers, "content-type");
                assert_eq!(content_type, Some("text/vtt; charset=utf-8"));
            }
            // DIFF-048：Python 为 500。
            "/api/subtitle-fonts/" | "/api/subtitle-fonts/system/NoSuchFont.ttc" => {
                assert_eq!(reply.status, 404, "{request}");
            }
            // 因机器而异，只对照形状。
            "/api/subtitle-fonts" => {
                assert_row_headers(&row, &reply);
                let keys = |body: &Value| {
                    let font = body["fonts"][0].as_object().unwrap();
                    font.keys().cloned().collect::<BTreeSet<_>>()
                };
                assert_eq!(keys(&reply.json()), keys(&row["json"]));
            }
            "/api/subtitle-fonts/default" => {
                let recorded = row["headers"].as_object_mut().unwrap();
                for name in ["content-length", "etag", "last-modified"] {
                    assert!(recorded.remove(name).is_some());
                    assert!(reply.headers.contains_key(name));
                }
                assert_row_headers(&row, &reply);
                assert_eq!(reply.body, &sample[..]);
            }
            _ => assert_row(&row, &reply),
        }
    }
}

/// 金标里每部影片匹配到的外挂字幕，包括没有字幕的影片。
#[tokio::test]
async fn external_subtitles_match_the_golden() {
    let world = world(MODULE).await;
    let app = mount(&world).await;
    let golden = golden("external_matching.json");
    let rows = golden["fixtures"].as_array().unwrap();
    assert_eq!(rows.len(), 24);
    for row in rows {
        let id = row["movie_id"].as_u64().unwrap();
        let tracks = app.get(&format!("/api/subtitle-tracks/{id}")).await.json();
        let matched = row["matched"].as_array().unwrap();
        let expected = matched.iter().map(|track| {
            json!({
                "index": track["index"], "stream_index": -1, "codec": track["codec"],
                "language": track["language"], "title": track["name"], "name": track["name"],
                "source": "external", "format": track["format"],
                "url": format!("/api/subtitle/{id}/{}", track["index"]),
                "is_external": true, "web_supported": track["web_supported"],
            })
        });
        assert_eq!(tracks, expected.collect::<Value>(), "{id}");

        let names = matched
            .iter()
            .map(|track| json!({ "index": track["index"], "name": track["name"] }));
        let path = format!("/internal/subtitles/movies/{id}/external");
        assert_eq!(app.get(&path).await.json(), names.collect::<Value>());
    }
    let missing = app.get("/internal/subtitles/movies/999999/external").await;
    assert_eq!(missing.status, 404);
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).map(|value| value.to_str().unwrap())
}

#[tokio::test]
async fn embedded_subtitles_match_the_golden() {
    let world = world(MODULE).await;
    provide_probe(&world);
    let app = mount(&world).await;
    let golden = golden("subtitle_conversion.json");
    for row in golden["embedded"].as_array().unwrap() {
        let track = format!("{}/{}", row["movie_id"], row["index"]);
        let mut first = None;
        // 第二次来自缓存。
        for _ in 0..2 {
            let reply = app.get(&format!("/api/subtitle/{track}")).await;
            assert_eq!(reply.status, 200, "{track}");
            if row["codec"] == "subrip" {
                assert_same_cues(reply.text(), row["preview"].as_str().unwrap());
            } else {
                assert_eq!(sha256(&reply.body), row["content_sha256"], "{track}");
            }
            first.get_or_insert_with(|| reply.body.clone());
            let expected = format!(
                "{}; charset=utf-8",
                row["route_media_type"].as_str().unwrap()
            );
            let sent = header(&reply.headers, "content-type");
            assert_eq!(sent, Some(expected.as_str()));
            let origin = header(&reply.headers, "access-control-allow-origin");
            assert_eq!(origin, Some("*"));
        }
        let content = app.get(&format!("/api/subtitle-content/{track}")).await;
        assert_eq!(Some(content.body), first);
        let origin = header(&content.headers, "access-control-allow-origin");
        assert_eq!(origin, None);
    }
}

/// Python 判对编码的文件逐字节相同；判错的（DIFF-046）得到原文。
#[tokio::test]
async fn external_subtitles_are_decoded_and_converted() {
    let world = world(MODULE).await;
    let app = mount(&world).await;
    let golden = golden("subtitle_conversion.json");
    let rows = golden["external"].as_array().unwrap();
    let recorded = |path: &str| {
        let row = rows.iter().find(|row| {
            let recorded = row["path"].as_str().unwrap();
            recorded.ends_with(path)
        });
        row.unwrap()["content_sha256"].as_str().unwrap()
    };
    for (track, path) in [
        ("6/1000", "S01E02.chs.srt"),
        ("6/1002", "S01E02.utf16.srt"),
        ("6/1003", "S01E02.utf8bom.srt"),
        ("11/1000", "单视频.chs.ass"),
        ("21/1000", "2160p.chi.ass"),
    ] {
        let reply = app.get(&format!("/api/subtitle/{track}")).await;
        assert_eq!(sha256(&reply.body), recorded(path), "{path}");
    }
    let big5 = "WEBVTT\n\n1\n00:00:00.100 --> 00:00:01.900\n繁體中文 Big5 外掛字幕\n\n\
                2\n00:00:02.000 --> 00:00:03.000\n第二行對白。\n";
    assert_eq!(app.get("/api/subtitle/6/1001").await.text(), big5);
    let gbk = app.get("/api/subtitle/5/1000").await;
    assert!(gbk.text().starts_with("WEBVTT\n\n1\n00:00:00.100 --> "));
    assert!(gbk.text().contains("简体中文 GBK 外挂字幕\n"));
}

#[tokio::test]
async fn invalid_requests_are_answered_like_fastapi() {
    let world = world(MODULE).await;
    let app = mount(&world).await;
    for path in [
        "6/1004",
        "6/-1",
        "6/0",
        "6/99999999999999999999",
        "1/1000",
        "999999/1000",
    ] {
        for route in ["subtitle", "subtitle-content"] {
            let reply = app.get(&format!("/api/{route}/{path}")).await;
            assert_eq!(reply.status, 404, "{route}/{path}");
            assert_eq!(reply.json(), json!({ "detail": "Not Found" }));
        }
    }
    let reply = app.get("/api/subtitle-file/a/b/x.srt").await;
    assert_eq!(reply.status, 422);
    let error = |name: &str, input: &str| {
        json!({
            "type": "int_parsing", "loc": ["path", name],
            "msg": "Input should be a valid integer, unable to parse string as an integer",
            "input": input,
        })
    };
    let expected = [error("movie_id", "a"), error("track_index", "b")];
    assert_eq!(reply.json(), json!({ "detail": expected }));
}

#[tokio::test]
async fn subtitle_files_are_served_unchanged_with_ranges() {
    let world = world(MODULE).await;
    let app = mount(&world).await;
    let uri = "/api/subtitle-file/6/1001/anything.srt";
    let dir = "fixtures/media/Anime/葬送的芙莉莲/Season 1";
    let disk = fs::read(workspace().join(dir).join("葬送的芙莉莲 S01E02.cht.srt")).unwrap();
    let whole = app.get(uri).await;
    assert_eq!(whole.body, disk);
    let content_type = header(&whole.headers, "content-type");
    assert_eq!(content_type, Some("text/plain; charset=utf-8"));
    let request = Request::get(uri).header("range", "bytes=-5");
    let part: Reply = app.send(request.body(Body::empty()).unwrap()).await;
    assert_eq!(part.status, 206);
    assert_eq!(part.body, disk[disk.len() - 5..]);
}
