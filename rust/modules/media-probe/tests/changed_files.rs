//! 会改动媒体文件的用例；单独一个程序，不影响 `golden.rs` 的媒体副本。

mod support;

use std::fs;

use axum::http::header;
use media_probe::MediaProbe;
use sdk::context::ModulePaths;
use sdk::testkit::{TestApp, TestWorld};
use serde_json::{json, Value};
use support::{linked_worlds, workspace, world};

const MODULE: &str = "media-probe";

async fn mount(world: &TestWorld) -> TestApp<MediaProbe> {
    world
        .mount(|platform| MediaProbe::new(platform).unwrap())
        .await
}

#[tokio::test]
async fn unknown_movies_and_missing_files() {
    let world = world(MODULE).await;
    let app = mount(&world).await;
    let unknown = app.get("/internal/media-probe/movies/999999").await;
    assert_eq!(
        (unknown.status.as_u16(), unknown.text()),
        (404, r#"{"detail":"Not Found"}"#)
    );
    assert_eq!(app.get("/api/media-info/abc").await.status, 422);

    let folder = workspace().join("fixtures/media/JAV/SNIS-001");
    fs::remove_file(folder.join("SNIS-001.mkv")).unwrap();
    fs::write(folder.join("SNIS-001.chs.mka"), "").unwrap();
    assert_eq!(app.get("/internal/media-probe/movies/18").await.status, 404);
    let info = app.get("/api/media-info/18").await;
    assert_eq!(info.headers[header::CONTENT_TYPE], "application/json");
    assert_eq!(
        info.text(),
        concat!(
            r#"{"duration":0,"video_codec":"","audio_codec":"","external_audio_tracks":[{"#,
            r#""path":"fixtures/media/JAV/SNIS-001/SNIS-001.chs.mka","name":"SNIS-001.chs.mka","#,
            r#""source":"external","language":"zh-cn","codec":"mka","format":"mka","#,
            r#""title":"SNIS-001.chs","is_external":true}]}"#
        )
    );
}

#[tokio::test]
async fn a_damaged_file_has_empty_fields_and_a_new_file_is_probed_again() {
    let world = world(MODULE).await;
    let app = mount(&world).await;
    let video = workspace().join("fixtures/media/JAV/ABP123/ABP123.mp4");
    let original = fs::read(&video).unwrap();
    fs::write(&video, "not a video").unwrap();
    let damaged = app.get("/api/media-info/17").await;
    assert_eq!(
        damaged.text(),
        concat!(
            r#"{"duration":0.0,"video_codec":"","audio_codec":"","audio_channels":0,"#,
            r#""container":"mp4","external_audio_tracks":[]}"#
        )
    );
    fs::write(&video, original).unwrap();
    let repaired = app.get("/api/media-info/17").await.json();
    assert_eq!(repaired["duration"], json!(2.0));
    assert_eq!(repaired["video_codec"], "h264");
}

// DIFF-112
#[tokio::test]
async fn a_file_outside_the_media_root_is_not_probed() {
    let world = world(MODULE).await;
    let db_path = world.context(1).db_path;
    let world = world.with_paths(ModulePaths {
        db_path,
        media_root: Some(workspace().join("fixtures/media/JAV")),
        ..ModulePaths::default()
    });
    let app = mount(&world).await;
    assert_eq!(app.get("/internal/media-probe/movies/1").await.status, 404);
    let info: Value = app.get("/api/media-info/1").await.json();
    assert_eq!(info["duration"], 0);
    assert_eq!(info["external_audio_tracks"], json!([]));
}

// DIFF-112
#[tokio::test]
async fn disabled_libraries_and_linked_folders_are_still_probed() {
    let name = "[ANi] Sousou no Frieren - 02 [1080P][Baha][WEB-DL][AAC AVC][CHT]";
    let folder = workspace().join("fixtures/media/Anime").join(name);
    fs::write(folder.join(format!("{name}.chs.mka")), "").unwrap();
    for world in linked_worlds(MODULE).await {
        let app = mount(&world).await;
        let info = app.get("/api/media-info/3").await.json();
        assert_eq!(info["video_codec"], "h264");
        let track = &info["external_audio_tracks"][0]["name"];
        assert_eq!(track, &json!(format!("{name}.chs.mka")));
    }
}
