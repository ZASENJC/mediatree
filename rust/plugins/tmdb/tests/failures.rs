//! DIFF-108：上游失败要报告给上层，不能当成“没有结果”。

mod support;

use plugin_support::error::Error;
use plugin_support::types::{HttpResponse, ResolveInput, ResolveMode, Scraper};
use plugin_tmdb::plugin::Tmdb;
use serde_json::{json, Value};
use support::{context, FakeHost};

fn full(folder: &str) -> ResolveInput {
    ResolveInput {
        mode: ResolveMode::Full,
        search_name: folder.to_string(),
        clean_title: None,
        code: String::new(),
        candidate_names: Vec::new(),
        movie_json: None,
    }
}

fn reply(status: u16, body: &str) -> Result<HttpResponse, String> {
    Ok(HttpResponse {
        status,
        headers: vec![("retry-after".to_string(), "7".to_string())],
        body: body.as_bytes().to_vec(),
    })
}

/// 五个接口各调用一次；`Ok(true)` 表示有结果。
fn calls(host: &mut FakeHost) -> Vec<(&'static str, Result<bool, Error>)> {
    let season = r#"{"series_id": 1399, "season_num": 2}"#;
    let rows = r#"{"results": [{"source": "tmdb", "source_id": 603}]}"#;
    let extras = |host: &mut FakeHost, kind: &str, args: &str| {
        let found = Tmdb::extras(host, &context("tmdb"), kind, args);
        found.map(|text| text != "null" && !text.contains(r#""backdrop_url": null"#))
    };
    vec![
        (
            "search",
            Tmdb::search(host, &context("tmdb_movie"), "Dune", None, 5)
                .map(|found| !found.is_empty()),
        ),
        (
            "detail",
            Tmdb::detail(host, &context("tmdb_movie"), "603", None).map(|found| found.is_some()),
        ),
        (
            "resolve",
            Tmdb::resolve(host, &context("auto"), &full("Dune tt0133093 [tmdbid=603]"))
                .map(|found| found.is_some()),
        ),
        (
            "resolve collection",
            Tmdb::resolve(host, &context("tmdb_collection"), &full("The Matrix"))
                .map(|found| found.is_some()),
        ),
        (
            "episodes",
            Tmdb::episodes(host, &context("tmdb_tv"), "1399", 2).map(|found| !found.is_empty()),
        ),
        ("extras", extras(host, "season", season)),
        ("search-backdrops", extras(host, "search-backdrops", rows)),
    ]
}

/// DIFF-108
#[test]
fn upstream_failures_are_reported_by_every_call() {
    let upstream = |text: &str| Error::Upstream(text.to_string());
    let url = "https://api.themoviedb.org/3/movie/603?api_key=test-token";
    for (outage, expected) in [
        (reply(401, "{}"), Error::Unauthorized),
        (reply(403, "{}"), Error::Unauthorized),
        (reply(429, "{}"), Error::RateLimited(7)),
        (reply(503, "{}"), upstream("TMDB 返回状态码 503")),
        (reply(200, "<html>"), upstream("TMDB 返回的数据无法识别")),
        (
            Err(format!("请求失败：{url}")),
            upstream("无法连接 TMDB，或响应超时"),
        ),
    ] {
        let mut host = FakeHost::new();
        host.outage = Some(outage);
        for (call, found) in calls(&mut host) {
            assert_eq!(found, Err(expected.clone()), "{call}");
        }
        assert!(host.cache.is_empty() && host.ttls.is_empty());
        if !matches!(expected, Error::Upstream(_)) {
            assert_eq!(host.requests.len(), 7, "每次调用只发一个请求");
            assert_eq!(host.logs.len(), 7);
        }
    }
}

/// DIFF-108
#[test]
fn missing_entries_are_not_failures() {
    let mut host = FakeHost::new();
    host.outage = Some(reply(404, "{}"));
    for (call, found) in calls(&mut host) {
        assert_eq!(found, Ok(false), "{call}");
    }
    assert!(host.cache.is_empty());
}

/// DIFF-108：没有配置令牌不是错误，上层据此改用 Bangumi。
#[test]
fn a_missing_token_is_not_a_failure() {
    let mut host = FakeHost::new();
    host.config.clear();
    for (call, found) in calls(&mut host) {
        assert_eq!(found, Ok(false), "{call}");
    }
    assert!(host.requests.is_empty());
}

/// DIFF-108：限流时季是“不知道”，恢复后重试能得到真正的答案。
#[test]
fn a_season_can_be_retried_after_the_limit() {
    let mut host = FakeHost::new();
    let season = |host: &mut FakeHost, number: u8| {
        let args = json!({"series_id": 1399, "season_num": number}).to_string();
        Tmdb::extras(host, &context("tmdb"), "season", &args)
    };
    host.outage = Some(reply(429, ""));
    assert_eq!(season(&mut host, 1), Err(Error::RateLimited(7)));
    host.outage = None;
    let found: Value = serde_json::from_str(&season(&mut host, 1).expect("季")).expect("JSON");
    assert_eq!(found["episodes"].as_array().map(Vec::len), Some(10));
    host.outage = Some(reply(429, ""));
    assert!(season(&mut host, 1).is_ok(), "已缓存");
}

/// DIFF-108：强制刷新遇到故障时，旧缓存留着。
#[test]
fn failures_keep_the_old_cache() {
    let keys = [
        "tmdb_search:movie:Dune",
        "tmdb_imdb:tt0133093",
        "tmdb_id:v3:movie:603",
    ];
    let mut host = FakeHost::new();
    host.outage = Some(reply(500, ""));
    let old = keys.map(|key| (key.to_string(), "old".to_string()));
    host.cache.extend(old.clone());
    let mut ctx = context("tmdb_movie");
    ctx.bypass_cache = true;
    assert!(Tmdb::resolve(&mut host, &ctx, &full("Dune tt0133093 [tmdbid=603]")).is_err());
    assert_eq!(host.cache, old.into());
}

/// DIFF-108：部分请求失败，后面仍找到结果就返回结果。
#[test]
fn later_results_outweigh_earlier_failures() {
    let input = ResolveInput {
        mode: ResolveMode::TitleSearch,
        clean_title: Some("Alpha Beta".to_string()),
        ..full("Gamma Delta")
    };
    let resolve = |first: u16, detail: u16| {
        let mut host = FakeHost::new();
        host.answer_search("movie", "Alpha%20Beta", &[]);
        host.answer_search("movie", "Gamma%20Delta", &[("Gamma Delta", "")]);
        host.answer_detail("movie", 1, detail, "命中");
        for (key, answer) in &mut host.synthetic {
            if key.contains("Alpha") {
                answer.0 = first;
            }
        }
        let found = Tmdb::resolve(&mut host, &context("tmdb_movie"), &input);
        (found.map(|found| found.is_some()), host.requests.len())
    };
    let status = |status: u16| Error::Upstream(format!("TMDB 返回状态码 {status}"));
    assert_eq!(resolve(500, 200), (Ok(true), 3));
    assert_eq!(resolve(500, 404), (Err(status(500)), 3));
    assert_eq!(resolve(200, 502), (Err(status(502)), 3));
    assert_eq!(resolve(429, 200), (Err(Error::RateLimited(60)), 1));
}

/// DIFF-108：整季列表已经得到，逐集详情被限流只少演职员，并且不再继续请求。
#[test]
fn episode_details_may_fail() {
    let numbers = json!([{"episode_number": 1}, {"episode_number": 2}, {"episode_number": 3}]);
    for (status, requests) in [(500, 4), (429, 2)] {
        let mut host = FakeHost::new();
        let season = "/tv/5/season/1";
        host.answer(
            &format!("{season}?language=zh-CN"),
            200,
            json!({"episodes": numbers}),
        );
        for episode in 1..=3 {
            let query = "append_to_response=credits&language=zh-CN";
            let path = format!("{season}/episode/{episode}?{query}");
            host.answer(&path, status, json!({}));
        }
        let found = Tmdb::episodes(&mut host, &context("tmdb_tv"), "5", 1).expect("整季列表");
        assert_eq!(found.len(), 3);
        assert_eq!(host.requests.len(), requests);
    }
}
