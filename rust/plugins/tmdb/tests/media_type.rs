//! 类型推断：`movie-json` 的读取与 Python 的数据库行一致。

mod support;

use plugin_support::json::parse;
use plugin_tmdb::detail::Kind;
use plugin_tmdb::media_type::scores;
use serde_json::{json, Value};
use support::golden;

fn rows(file: &str) -> Vec<Value> {
    let golden = golden(&format!("naming/{file}"));
    let rows = golden["results"].as_array().expect("results").clone();
    assert_eq!(golden["count"], rows.len());
    rows
}

fn texts(value: &Value) -> Vec<&str> {
    let items = value.as_array().map(Vec::as_slice).unwrap_or_default();
    items.iter().filter_map(Value::as_str).collect()
}

#[test]
fn media_type() {
    for row in rows("title_match.media_type.json") {
        let movie = parse(&row["movie"].to_string()).expect("movie");
        let found = scores(&movie, &texts(&row["candidate_names"]));
        assert_eq!(json!(found.movie), row["debug"]["movie_score"], "{row}");
        assert_eq!(json!(found.tv), row["debug"]["tv_score"], "{row}");
        assert_eq!(
            json!(found.leader(2).map(Kind::as_str)),
            row["inferred"],
            "{row}"
        );
    }
}

/// 目录统计由调用方放进 `movie-json`，分值与 Python 直接读目录时相同。
#[test]
fn directory_hints() {
    let scores = |movie: Value| {
        let movie = parse(&movie.to_string()).expect("movie");
        let found = scores(&movie, &["Show CD1"]);
        (found.movie, found.tv)
    };
    let movie = |count: i64, episodes: bool| json!({"path": "/m/a.mkv", "directory_video_count": count, "directory_has_episodes": episodes});
    assert_eq!(scores(json!({"path": "/m/a.mkv"})), (2, 0));
    assert_eq!(scores(movie(1, false)), (4, 0));
    assert_eq!(scores(movie(2, false)), (5, 0));
    assert_eq!(scores(movie(2, true)), (2, 4));
}
