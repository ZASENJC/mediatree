//! 对照金标与语料，并以独立进程运行。

mod support;

use std::fs;
use std::os::unix::fs::PermissionsExt as _;

use futures_util::future::join_all;
use media_probe::MediaProbe;
use sdk::testkit::{TestApp, TestWorld};
use serde_json::json;
use support::{corpus, golden, world};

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
    let world = world(MODULE).await;
    let tools = world.dir().join("tools");
    let calls = world.dir().join("calls");
    fs::create_dir(&tools).unwrap();
    let wrapper = tools.join("ffprobe");
    let real = std::env::var("PATH").unwrap();
    let script = format!(
        "#!/bin/sh\necho x >> '{}'\nPATH='{real}' exec ffprobe \"$@\"\n",
        calls.display()
    );
    fs::write(&wrapper, script).unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{real}", tools.display());
    let world = world.with_env("PATH", path);

    let program = env!("CARGO_BIN_EXE_mod-media-probe");
    let mut process = world.spawn(program, 1);
    process.wait_ready().await;
    let replies = join_all((0..10).map(|_| process.get("/api/media-info/5"))).await;
    for reply in &replies {
        assert_eq!(reply.json()["duration"], json!(2.005));
    }
    assert_eq!(fs::read_to_string(&calls).unwrap().lines().count(), 1);

    process.kill();
    let mut process = world.spawn(program, 2);
    process.wait_ready().await;
    assert_eq!(
        process.get("/api/media-info/5").await.json(),
        replies[0].json()
    );
    assert!(process.terminate().await.success(), "{}", process.logs());
}
