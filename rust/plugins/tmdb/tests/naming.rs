//! 标题清洗与匹配的金标（`fixtures/golden/naming`）。

mod support;

use plugin_support::json::parse;
use plugin_tmdb::detail::Kind;
use plugin_tmdb::ids::{extract_imdb_id, extract_tmdb_token, media_type_scores};
use plugin_tmdb::naming::*;
use serde_json::{json, Value};
use support::golden;

fn rows(file: &str) -> Vec<Value> {
    let golden = golden(&format!("naming/{file}"));
    let rows = golden["results"].as_array().expect("results").clone();
    assert_eq!(golden["count"], rows.len());
    rows
}

fn text<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or_default()
}

fn texts(value: &Value) -> Vec<&str> {
    let items = value.as_array().map(Vec::as_slice).unwrap_or_default();
    items.iter().filter_map(Value::as_str).collect()
}

#[test]
fn cleaning() {
    for row in rows("title_match.cleaning.json") {
        let input = text(&row, "input");
        let actual = json!({
            "input": input,
            "remove_tmdb_id_token": remove_tmdb_id_token(input),
            "clean_folder_name": clean_folder_name(input),
            "generate_folder_identifier": generate_folder_identifier(input),
            "extract_cjk": extract_cjk(input),
            "extract_alpha": extract_alpha(input),
            "extract_romaji": extract_romaji(input),
        });
        assert_eq!(actual, row);
    }
}

#[test]
fn ids() {
    for row in rows("title_match.tmdb.json") {
        let input = text(&row, "input");
        assert_eq!(
            json!(extract_imdb_id(input)),
            row["extract_imdb_id"],
            "{input}"
        );
        let token = extract_tmdb_token(input);
        assert_eq!(
            json!(token.map(|t| t.id)),
            row["extract_tmdb_id"],
            "{input}"
        );
        let kind = token.and_then(|t| t.kind).map(Kind::as_str);
        assert_eq!(
            json!(kind),
            row["extract_tmdb_ref"].get(1).cloned().unwrap_or_default(),
            "{input}"
        );
    }
}

#[test]
fn queries() {
    for row in rows("title_match.search.json") {
        let raw = text(&row, "raw_title");
        let fallbacks = texts(&row["fallback_names"]);
        let aliases: Vec<String> = texts(&row["extra_aliases"])
            .iter()
            .map(|a| a.to_string())
            .collect();
        assert_eq!(
            json!(strip_search_noise(raw)),
            row["_strip_search_noise"],
            "{raw}"
        );
        assert_eq!(
            json!(build_search_queries(raw, &fallbacks, &aliases)),
            row["build_search_queries"],
            "{raw}"
        );
        assert_eq!(
            json!(clean_search_title(raw, &fallbacks)),
            row["clean_search_title"],
            "{raw}"
        );
        assert_eq!(
            json!(is_specific_search_query(raw)),
            row["is_specific_search_query"],
            "{raw}"
        );
        assert_eq!(
            json!(is_useful_search_query(raw)),
            row["is_useful_search_query"],
            "{raw}"
        );
    }
}

#[test]
fn matching() {
    for row in rows("title_match.matching.json") {
        let actual = title_matches(
            text(&row, "scraped"),
            text(&row, "folder"),
            text(&row, "code"),
        );
        assert_eq!(json!(actual), row["title_matches"], "{row}");
    }
}

#[test]
fn media_type() {
    for row in rows("title_match.media_type.json") {
        let movie = parse(&row["movie"].to_string()).expect("movie");
        let scores = media_type_scores(&movie, &texts(&row["candidate_names"]));
        assert_eq!(json!(scores.movie), row["debug"]["movie_score"], "{row}");
        assert_eq!(json!(scores.tv), row["debug"]["tv_score"], "{row}");
        assert_eq!(
            json!(scores.leader(2).map(Kind::as_str)),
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
        let scores = media_type_scores(&movie, &["Show CD1"]);
        (scores.movie, scores.tv)
    };
    let movie = |count: i64, episodes: bool| json!({"path": "/m/a.mkv", "directory_video_count": count, "directory_has_episodes": episodes});
    assert_eq!(scores(json!({"path": "/m/a.mkv"})), (2, 0));
    assert_eq!(scores(movie(1, false)), (4, 0));
    assert_eq!(scores(movie(2, false)), (5, 0));
    assert_eq!(scores(movie(2, true)), (2, 4));
}
