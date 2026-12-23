//! A scan of the fixture library against the rows Python wrote for it (`scan_run.json`).

mod support;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

use sdk::TaskState;
use serde_json::{json, Value};
use support::Rig;

const ROWS: &str = "SELECT json_object('path', path, 'code', code, 'title', title, \
    'folder_levels', folder_levels, 'content_role', content_role, \
    'special_parent_levels', special_parent_levels, 'local_metadata', local_metadata, \
    'clean_title', clean_title, 'episode_number', episode_number, \
    'display_title', display_title, 'external_audio_tracks', external_audio_tracks, \
    'created_at', created_at, 'updated_at', '<now>') FROM movies ORDER BY id";

fn repo() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."))
}

fn golden(name: &str) -> Value {
    let path = repo().join("fixtures/golden/scan").join(name);
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

/// Copies the fixture library and gives its folders the time the goldens were made with.
fn copy_library(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_library(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_577_836_800);
    fs::File::open(to).unwrap().set_modified(time).unwrap();
}

fn by_path(rows: impl IntoIterator<Item = Value>) -> BTreeMap<String, Value> {
    rows.into_iter()
        .map(|row| (row["path"].as_str().unwrap().to_owned(), row))
        .collect()
}

/// The recorded rows with the approved differences.
fn expected_rows(run: &Value, root: &str) -> BTreeMap<String, Value> {
    let recorded = run["rows_in_insert_order"].to_string();
    let rows: Vec<Value> = serde_json::from_str(&recorded.replace("fixtures/media", root)).unwrap();
    // DIFF-047: Python went into hidden folders and only skipped them next to a video.
    let is_skipped = |row: &Value| {
        let path = row["path"].as_str().unwrap();
        path.contains("/.hidden/") || path.contains("/__MACOSX/")
    };
    let mut rows = by_path(rows.into_iter().filter(|row| !is_skipped(row)));
    for row in rows.values_mut() {
        // DIFF-031: encoder names are no codes, so the title takes their place.
        if ["HEVC-10", "MA-10", "X2-64", "X2-65"].contains(&row["code"].as_str().unwrap()) {
            row["code"] = row["clean_title"].clone();
        }
        recognize_dashed_episode(row);
        // DIFF-045: the NFO counts now.
        if row["folder_levels"]
            .as_str()
            .unwrap()
            .contains("The.Matrix.1999")
        {
            let nfo = &golden("parse_nfo.json")["results"][2]["expected_after_diff_045"];
            row["title"] = nfo["title"].clone();
            let metadata = row["local_metadata"].as_str().unwrap();
            row["local_metadata"] = serde_json::from_str(metadata).unwrap();
        }
    }
    rows
}

/// `Show - 01` is episode 1 of `Show` now (DIFF-116).
fn recognize_dashed_episode(row: &mut Value) {
    let old = row["clean_title"].as_str().unwrap().to_owned();
    let Some((title, number)) = old.split_once(" - ") else {
        return;
    };
    let episode: i64 = number.parse().unwrap();
    for column in ["code", "title", "clean_title"] {
        if row[column] == old.as_str() {
            row[column] = title.into();
        }
    }
    row["display_title"] = format!("{title} - EP{number}").into();
    row["episode_number"] = episode.into();
    let naming = |title: &str, episode: &str, label: &str, display: &str| {
        format!(
            r#""clean_title": "{title}", "episode": {episode}, "episode_label": "{label}", "display_title": "{display}""#
        )
    };
    let label = format!("EP{number}");
    let display = format!("{title} - {label}");
    let metadata = row["local_metadata"].as_str().unwrap().replace(
        &naming(&old, "null", "", &old),
        &naming(title, &episode.to_string(), &label, &display),
    );
    row["local_metadata"] = metadata.into();
}

/// Takes the NFO out of `local_metadata`, which leaves it parsed; the unit tests compare it.
fn without_nfo(mut row: Value) -> Value {
    let mut metadata: Value =
        serde_json::from_str(row["local_metadata"].as_str().unwrap()).unwrap();
    if metadata.as_object_mut().unwrap().remove("nfo").is_some() {
        row["local_metadata"] = metadata;
    }
    row
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scan_writes_the_rows_python_wrote() {
    let rig = Rig::new().await;
    let root = rig.library("media").await;
    copy_library(&repo().join("fixtures/media"), Path::new(&root));
    let run = golden("scan_run.json");
    let expected = expected_rows(&run, &root);
    assert_eq!(expected.len(), 22);

    let module = rig.spawn(1).await;
    let mut ids = Vec::new();
    // Python: "run twice and the second run also reports 0".
    for _ in 0..2 {
        module
            .get(&format!("/api/scan?wait=0&media_root={root}"))
            .await;
        let task = rig.settled().await;
        assert_eq!(task.state, TaskState::Done, "{}", module.logs());
        let mut result = run["result"].clone();
        result["media_root"] = json!(root);
        result["total"] = json!(expected.len());
        assert_eq!(task.result, result);

        let rows = rig.column(ROWS).into_iter();
        let rows = rows.map(|row| without_nfo(serde_json::from_str(&row).unwrap()));
        let rows = by_path(rows);
        for (path, expected) in &expected {
            assert_eq!(&rows[path], expected, "{path}");
        }
        assert_eq!(rows.len(), expected.len());
        ids.push(rig.movies());
    }
    assert_eq!(ids[0], ids[1]);
}
