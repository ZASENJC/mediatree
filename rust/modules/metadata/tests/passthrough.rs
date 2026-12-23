//! TMDB 只读接口：没有令牌、上游没有或出错时的回答，以及目录对应哪个条目。

mod support;

use axum::http::StatusCode;
use axum::response::Response;
use sdk::testkit::TestApp;
use sdk::web::percent_encode;
use serde_json::{json, Value};
use support::{fail, found, nothing, Rig, Seed};

const ROOT: &str = "/media/library";
const OTHER: &str = "/media/other";

/// 接口、交给插件的参数、没有结果时的回答。
fn reads() -> [(&'static str, &'static str, Value, Value); 9] {
    let lists = |names: &[&str]| -> Value { names.iter().map(|&name| (name, json!([]))).collect() };
    let film = json!({ "tmdb_id": 603, "media_type": "movie" });
    let show = json!({ "tmdb_id": 1399, "media_type": "tv" });
    [
        (
            "/api/tmdb-images/603",
            "images",
            film,
            lists(&["posters", "backdrops", "logos"]),
        ),
        (
            "/api/tmdb-videos/1399?media_type=tv",
            "videos",
            show.clone(),
            lists(&["results"]),
        ),
        (
            "/api/tmdb-keywords/1399?media_type=tv",
            "keywords",
            show,
            lists(&["keywords"]),
        ),
        (
            "/api/tmdb-reviews/603?page=2",
            "reviews",
            json!({ "tmdb_id": 603, "media_type": "movie", "page": 2 }),
            json!({ "results": [], "page": 1, "total_pages": 0, "total_results": 0 }),
        ),
        (
            "/api/release-dates/603",
            "release-dates",
            json!({ "tmdb_id": 603 }),
            lists(&["results"]),
        ),
        (
            "/api/person/6384/credits",
            "person-credits",
            json!({ "person_id": 6384 }),
            lists(&["cast", "crew"]),
        ),
        (
            "/api/person-images/6384",
            "person-images",
            json!({ "person_id": 6384 }),
            lists(&["profiles"]),
        ),
        (
            "/api/season-images/1399/2",
            "season-images",
            json!({ "series_id": 1399, "season_num": 2 }),
            lists(&["posters"]),
        ),
        (
            "/api/episode-images/1399/2/3",
            "episode-images",
            json!({ "series_id": 1399, "season_num": 2, "ep_num": 3 }),
            lists(&["stills"]),
        ),
    ]
}

async fn get(app: &TestApp<metadata::Metadata>, path: &str) -> (StatusCode, Value) {
    let answer = app.get(path).await;
    (answer.status, answer.json())
}

async fn rig(seed: Seed, secret: &str, answer: fn(&Value) -> Response) -> Rig {
    let rig = Rig::new(seed).await;
    let host = rig.world.host();
    if !secret.is_empty() {
        host.set_config(secret, json!("a-secret"));
    }
    let answer = move |call: &Value| Some(answer(call));
    rig.plugins.script(host, "tmdb", answer);
    rig
}

#[tokio::test(flavor = "multi_thread")]
async fn a_token_or_an_api_key_is_needed() {
    let person = |_: &Value| found(json!({ "name": "人物" }));
    let bare = rig(Seed::default(), "", person).await;
    let app = bare.app().await;
    let paths = reads().map(|(path, ..)| path);
    for path in paths
        .iter()
        .chain(&["/api/person/1", "/api/folder-backdrops"])
    {
        let answer = json!({ "detail": "TMDB not configured" });
        let expected = (StatusCode::SERVICE_UNAVAILABLE, answer);
        assert_eq!(get(&app, path).await, expected, "{path}");
    }
    assert_eq!(bare.plugins.calls(), []);
    for secret in ["tmdb_access_token", "tmdb_api_key"] {
        let rig = rig(Seed::default(), secret, person).await;
        let answer = get(&rig.app().await, "/api/person/1").await;
        assert_eq!(answer, (StatusCode::OK, json!({ "name": "人物" })));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_found_and_failures_give_empty_answers() {
    let answers: [fn(&Value) -> Response; 2] =
        [|_| nothing(), |_| fail("invalid-input", "参数不对")];
    for answer in answers {
        let rig = rig(Seed::default(), "tmdb_access_token", answer).await;
        let app = rig.app().await;
        for (path, kind, args, empty) in reads() {
            assert_eq!(get(&app, path).await, (StatusCode::OK, empty), "{path}");
            let call = rig.plugins.calls().pop().unwrap().1;
            assert_eq!(call["kind"], kind, "{path}");
            assert_eq!(call["args_json"], args.to_string(), "{path}");
        }
        let missing = json!({ "detail": "Person not found" });
        let answer = get(&app, "/api/person/6384").await;
        assert_eq!(answer, (StatusCode::NOT_FOUND, missing));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_shows_the_artwork_of_its_title() {
    let title = |id: i64, kind: &str| json!({ "tmdb_id": id, "tmdb_type": kind });
    let special = json!({ "tmdb_id": 999, "content_role": "special" });
    let seed = Seed::default()
        .movie(ROOT, "剧/第 1 季", "1.mkv", &title(1, "tv"))
        .movie(ROOT, "剧", "剧场版.mkv", &title(2, "movie"))
        .movie(ROOT, "剧集", "x.mkv", &title(3, "tv"))
        .movie(ROOT, "合集/第 1 部", "x.mkv", &title(4, ""))
        .movie(ROOT, "只有花絮/sp", "x.mkv", &special)
        .movie(ROOT, "标记 [tmdbid=5][tmdbtype=tv]", "x.mkv", &json!({}))
        .movie(ROOT, "没有匹配", "x.mkv", &json!({}))
        .movie(OTHER, "剧", "x.mkv", &title(6, "tv"));
    let images = |_: &Value| {
        found(json!({
            "posters": [{ "url": "p" }], "backdrops": [{ "url": "b" }], "logos": [{ "url": "l" }],
        }))
    };
    let rig = rig(seed, "tmdb_access_token", images).await;
    let app = rig.app().await;
    let cases = [
        ("剧", ROOT, Some((2, "movie"))),
        ("剧", OTHER, Some((6, "tv"))),
        ("合集", ROOT, Some((4, "movie"))),
        ("合集", "", Some((4, "movie"))),
        ("合集", OTHER, None),
        ("标记 [tmdbid=5][tmdbtype=tv]", ROOT, Some((5, "tv"))),
        // DIFF-020
        ("只有花絮", ROOT, None),
        ("没有匹配", ROOT, None),
        ("", ROOT, None),
    ];
    for (count, (path, library, title)) in cases.into_iter().enumerate() {
        let [folder, root] = [path, library].map(percent_encode);
        let uri = format!("/api/folder-backdrops?path={folder}&media_root={root}");
        let before = rig.plugins.calls().len();
        let (status, answer) = get(&app, &uri).await;
        assert_eq!(status, StatusCode::OK);
        let calls = rig.plugins.calls().split_off(before);
        if let Some((id, media_type)) = title {
            let expected = json!({ "backdrops": [{ "url": "b" }], "logos": [{ "url": "l" }] });
            assert_eq!(answer, expected, "{count} {path}");
            let args = json!({ "tmdb_id": id, "media_type": media_type });
            assert_eq!(calls[0].1["args_json"], args.to_string(), "{count} {path}");
        } else {
            let expected = json!({ "backdrops": [], "logos": [] });
            assert_eq!(answer, expected, "{count} {path}");
            assert_eq!(calls, [], "{count} {path}");
        }
    }
}
