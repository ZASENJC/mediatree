//! 对照金标与语料，并以独立进程运行。

mod support;

use std::time::Duration;

use axum::body::{to_bytes, Body};
use axum::http::Request;
use futures_util::future::join_all;
use futures_util::stream::{FuturesUnordered, StreamExt as _};
use media_probe::MediaProbe;
use sdk::testkit::{eventually, TestApp, TestWorld};
use serde_json::{json, Value};
use support::{assert_contract, assert_row, corpus, golden, matrix, started, with_fake, world};

const MODULE: &str = "media-probe";

async fn mount(world: &TestWorld) -> TestApp<MediaProbe> {
    world
        .mount(|platform| MediaProbe::new(platform).unwrap())
        .await
}

#[tokio::test]
async fn replays_the_http_corpus() {
    let world = world(MODULE).await;
    let app = mount(&world).await;
    for case in corpus("media_probe") {
        case.assert_matches(&app.send(case.request()).await);
    }
}

#[test]
fn the_manifest_matches_the_route_contract() {
    assert_contract(include_str!("../module.json"));
}

#[tokio::test]
async fn replays_the_route_matrix() {
    let world = world(MODULE).await;
    let app = mount(&world).await;
    for mut row in matrix("media_probe") {
        // 录制时的替身把这一列留成了未解析的字符串。
        if let Some(tracks) = row.pointer_mut("/json/external_audio_tracks") {
            *tracks = serde_json::from_str(tracks.as_str().unwrap()).unwrap();
        }
        assert_row(&row, &app.get(row["request"].as_str().unwrap()).await);
    }
}

#[tokio::test]
async fn matches_the_golden_for_every_fixture_video() {
    let world = world(MODULE).await;
    let app = mount(&world).await;
    let golden = golden("probe.json");
    for row in golden["rows"].as_array().unwrap() {
        let id = &row["movie_id"];
        let mut info = app.get(&format!("/api/media-info/{id}")).await.json();
        let tracks = info
            .as_object_mut()
            .unwrap()
            .remove("external_audio_tracks");
        assert!(tracks.unwrap().is_array());
        assert_eq!(info, row["media_info"], "movie {id}");

        let uri = format!("/internal/media-probe/movies/{id}");
        let probe = app.get(&uri).await.json();
        let streams = probe["streams"].as_array().unwrap();
        let wanted = row["streams"].as_array().unwrap();
        assert_eq!(streams.len(), wanted.len(), "movie {id}");
        for (stream, wanted) in streams.iter().zip(wanted) {
            for key in ["index", "codec_type", "codec_name", "language", "title"] {
                assert_eq!(stream[key], wanted[key], "movie {id}: {key}");
            }
            assert_eq!(stream["channels"], wanted["channels"].as_i64().unwrap_or(0));
        }
    }
}

#[tokio::test]
async fn as_a_process_it_probes_once_and_recovers_from_kill_9() {
    let real = "PATH=\"$REAL_PATH\" exec ffprobe \"$@\"";
    let world = with_fake(world(MODULE).await, "ffprobe", real);
    let program = env!("CARGO_BIN_EXE_mod-media-probe");
    let mut process = world.spawn(program, 1);
    process.wait_ready().await;
    let replies = join_all((0..10).map(|_| process.get("/api/media-info/5"))).await;
    for reply in &replies {
        assert_eq!(reply.json()["duration"], json!(2.005));
    }
    assert_eq!(started(&world).len(), 1);

    process.kill();
    let mut process = world.spawn(program, 2);
    process.wait_ready().await;
    assert_eq!(
        process.get("/api/media-info/5").await.json(),
        replies[0].json()
    );
    assert!(process.terminate().await.success(), "{}", process.logs());
}

/// DIFF-010、DIFF-112：ffprobe 卡住时最多占用四个进程，其他请求照常，超时后按读不出信息答复。
#[tokio::test]
async fn stuck_probes_are_limited_and_time_out() {
    let world = with_fake(world(MODULE).await, "ffprobe", "exec sleep 60");
    let mut process = world.spawn(env!("CARGO_BIN_EXE_mod-media-probe"), 1);
    process.wait_ready().await;
    // 测试客户端默认只等 5 秒，ffprobe 的期限是 15 秒。
    let client = process
        .client()
        .clone()
        .with_timeout(Duration::from_secs(30));
    let probe = |id: u32| {
        let request = Request::get(format!("/api/media-info/{id}")).header("x-mt-auth", "app");
        client.send(request.body(Body::empty()).unwrap())
    };
    let mut stuck: FuturesUnordered<_> = (1..=6).map(probe).collect();
    let others = async {
        eventually("four probes run", || started(&world).len() == 4).await;
        let answered = tokio::time::timeout(
            Duration::from_secs(1),
            process.get("/api/media-info/999999"),
        );
        assert_eq!(answered.await.unwrap().status, 404);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(started(&world).len(), 4);
    };
    let (first, ()) = tokio::join!(stuck.next(), others);
    let first = first.unwrap().unwrap();
    assert_eq!(first.status(), 200);
    let body = to_bytes(first.into_body(), usize::MAX).await.unwrap();
    let info: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(info["duration"], json!(0.0));
    // 空出的位置轮到排队的请求。
    eventually("a waiting probe runs", || started(&world).len() > 4).await;
}
