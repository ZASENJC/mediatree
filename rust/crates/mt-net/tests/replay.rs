//! The A7 recordings, through the public client. The expected keys were printed by
//! `replay_key` in `tools/golden/upstream_replay.py`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use mt_net::{replay_key, Client, Hosts, NetError, Policy, Replay, Request, Source, MAX_BODY};
use serde_json::Value;
use tokio::time::Instant;
use url::Url;

fn upstream() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../fixtures/upstream")
}

fn client(replay: Replay) -> Client {
    let policy = Policy {
        source: Source::ThirdParty,
        hosts: Hosts::new(["themoviedb.org", "tmdb.org", "bgm.tv", "javdatabase.com"]).unwrap(),
        min_interval: Duration::ZERO,
        timeout: Duration::from_secs(10),
        max_body: MAX_BODY,
        max_redirects: 5,
    };
    Client::new(Arc::new(replay), policy)
}

fn soon() -> Instant {
    Instant::now() + Duration::from_secs(30)
}

#[tokio::test]
async fn every_recording_is_found_and_returned_unchanged() {
    let client = client(Replay::load(&upstream()).unwrap());
    let tape = std::fs::read_to_string(upstream().join("tape.jsonl")).unwrap();
    let rows: Vec<Value> = tape
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(rows.len() > 300);
    for row in rows {
        let text = |name: &str| row[name].as_str().unwrap();
        let (method, url) = text("replay_key").split_once(' ').unwrap();
        assert_eq!(
            replay_key(method, &Url::parse(url).unwrap()),
            text("replay_key")
        );

        let response = client.fetch(Request::get(url), soon()).await.unwrap();
        assert_eq!(u64::from(response.status), row["status"].as_u64().unwrap());
        assert_eq!(response.header("Content-Type"), Some(text("content_type")));
        let body = std::fs::read(upstream().join(text("body_path"))).unwrap();
        assert_eq!(response.body, body);
    }
}

#[test]
fn the_key_ignores_order_encoding_and_credentials() {
    for (url, key) in [
        (
            "https://API.themoviedb.org/3/x?query=%E5%AF%84%20a&language=zh%2Cnull&api_key=k",
            "GET https://api.themoviedb.org/3/x?api_key=REDACTED&language=zh%2Cnull&query=%E5%AF%84%20a",
        ),
        (
            "https://api.themoviedb.org/3/x?language=zh,null&query=寄+a&API_KEY=other&empty",
            "GET https://api.themoviedb.org/3/x?API_KEY=REDACTED&empty=&language=zh%2Cnull&query=%E5%AF%84%20a",
        ),
        (
            "https://api.bgm.tv/search/subject/攻壳 (1)!~",
            "GET https://api.bgm.tv/search/subject/%E6%94%BB%E5%A3%B3%20(1)!~",
        ),
        (
            "https://a.b/x%2Fy?a=%2541&b=%zz&=1&&c=1&c=0",
            "GET https://a.b/x/y?=1&a=A&b=%25zz&c=0&c=1",
        ),
    ] {
        assert_eq!(replay_key("get", &Url::parse(url).unwrap()), key);
    }
}

#[tokio::test]
async fn an_unrecorded_request_fails_without_naming_credentials() {
    let client = client(Replay::default());
    let request = Request::get("https://api.themoviedb.org/3/movie/1?api_key=secret");
    let refused = client.fetch(request, soon()).await.unwrap_err();
    assert!(matches!(refused, NetError::NotRecorded(_)));
    assert!(!refused.to_string().contains("secret"));
}

#[tokio::test]
async fn a_damaged_or_missing_tape_is_an_error() {
    let directory = tempfile::tempdir().unwrap();
    assert!(Replay::load(directory.path()).is_err());
    let row = r#"{"replay_key":"GET https://bgm.tv/","status":200,"body_path":"body","body_sha256":"00"}"#;
    std::fs::write(directory.path().join("tape.jsonl"), row).unwrap();
    std::fs::write(directory.path().join("body"), "changed").unwrap();
    let client = client(Replay::load(directory.path()).unwrap());
    let refused = client.fetch(Request::get("https://bgm.tv/"), soon()).await;
    assert!(matches!(refused, Err(NetError::Upstream(_))));
}
