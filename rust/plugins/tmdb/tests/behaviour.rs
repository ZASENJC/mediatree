//! 录制覆盖不到的分支：鉴权、失败、缓存与解析顺序。响应为合成数据。

mod support;

use plugin_support::error::Error;
use plugin_support::types::{
    ApplyFields, Host, HttpRequest, HttpResponse, Level, ResolveInput, ResolveMode, Resolved,
    Scraper,
};
use plugin_tmdb::plugin::Tmdb;
use serde_json::json;
use std::collections::BTreeMap;
use support::{context, FakeHost};

fn config(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    let owned = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string()));
    owned.collect()
}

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

fn picked(found: &Option<Resolved>) -> Option<(&str, &str, bool)> {
    let found = found.as_ref()?;
    let ApplyFields {
        source_id,
        tmdb_type,
        ..
    } = &found.fields;
    assert_ne!(found.exact_match, found.search_match_passed);
    Some((
        tmdb_type.as_deref()?,
        source_id.as_deref()?,
        found.exact_match,
    ))
}

#[test]
fn credentials() {
    let token = ("tmdb_access_token", "tok");
    let key = ("tmdb_api_key", "k y");
    for (pairs, header, suffix) in [
        (vec![token], Some("Bearer tok"), ""),
        (vec![token, key], Some("Bearer tok"), ""),
        (vec![key], None, "&api_key=k%20y"),
        (vec![key, ("tmdb_access_token", "")], None, "&api_key=k%20y"),
    ] {
        let mut host = FakeHost::new();
        host.config = config(&pairs);
        let redacted = if suffix.is_empty() {
            ""
        } else {
            "api_key=REDACTED&"
        };
        let path = format!("/search/movie?{redacted}language=zh-CN&query=x");
        host.answer(&path, 200, json!({"results": []}));
        let found = Tmdb::search(&mut host, &context("tmdb_movie"), "x", None, 5);
        assert_eq!(found, Ok(Vec::new()));
        let request = &host.requests[0];
        let sent = request
            .headers
            .iter()
            .find(|(name, _)| name == "Authorization");
        assert_eq!(sent.map(|(_, value)| value.as_str()), header);
        assert_eq!(request.url.contains("api_key"), !suffix.is_empty());
        assert!(request.url.ends_with(suffix));
        assert_eq!(request.timeout_ms, 10_000);
    }
}

/// 宿主的网络错误里带着完整 URL。
struct Offline(Vec<String>);

impl Host for Offline {
    fn http_get(&mut self, request: HttpRequest) -> Result<HttpResponse, String> {
        Err(format!("connect failed: {}", request.url))
    }
    fn cache_get(&mut self, _: &str) -> Option<String> {
        None
    }
    fn cache_put(&mut self, _: &str, _: &str, _: u32) {}
    fn log(&mut self, _: Level, message: &str) {
        self.0.push(message.to_string());
    }
    fn config_get(&mut self, key: &str) -> Option<String> {
        (key == "tmdb_api_key").then(|| "s3cret key".to_string())
    }
}

#[test]
fn api_key_never_reaches_logs_or_errors() {
    let mut host = Offline(Vec::new());
    let found = Tmdb::detail(&mut host, &context("tmdb_movie"), "603", None);
    let expected = "无法连接 TMDB，或响应超时".to_string();
    assert_eq!(found, Err(Error::Upstream(expected)));
    assert!(host.0[0].contains("connect failed"));
    assert!(!host.0[0].contains("s3cret"), "{}", host.0[0]);
}

#[test]
fn failures_are_logged_and_not_cached() {
    for (status, body, logged) in [
        (404, json!({}), 0),
        (500, json!({}), 1),
        (200, json!([]), 1),
        (200, json!({"title": "x", "genres": [{"id": 1}]}), 1),
        (200, json!({"title": "x", "credits": {"cast": 1}}), 1),
    ] {
        let mut host = FakeHost::new();
        host.answer_detail("movie", 7, 200, "");
        let answer = host.synthetic.values_mut().next().expect("响应");
        *answer = (status, body.to_string());
        let found = Tmdb::detail(&mut host, &context("tmdb_movie"), "7", None);
        assert_eq!(found.is_err(), logged > 0, "{status} {body}");
        assert_eq!(found.unwrap_or_default(), None);
        assert_eq!(host.logs.len(), logged, "{status} {body}");
        assert!(host.cache.is_empty());
    }
    let mut host = FakeHost::new();
    let found = Tmdb::detail(&mut host, &context("tmdb_movie"), "../3/account", None);
    assert_eq!(found, Ok(None));
    assert!(host.requests.is_empty(), "ID 只能是数字");
}

#[test]
fn bypass_skips_reads_but_still_writes() {
    let mut host = FakeHost::new();
    host.answer_detail("movie", 7, 200, "新标题");
    let key = "tmdb_id:v3:movie:7";
    host.cache
        .insert(key.into(), r#"{"title": "旧标题"}"#.into());
    let mut ctx = context("tmdb_movie");
    let title = |host: &mut FakeHost, ctx: &_| {
        let found = Tmdb::detail(host, ctx, "7", None).expect("上游正常");
        found?.title
    };
    assert_eq!(title(&mut host, &ctx).as_deref(), Some("旧标题"));
    ctx.bypass_cache = true;
    host.cache_reads.clear();
    assert_eq!(title(&mut host, &ctx).as_deref(), Some("新标题"));
    assert!(host.cache_reads.is_empty());
    assert!(host.cache[key].contains("新标题"));
    assert_eq!(host.ttls, [7 * 24 * 60 * 60]);
}

/// 覆写语言不能读到默认语言已缓存的结果。
#[test]
fn language_override_has_its_own_cache_entry() {
    let mut host = FakeHost::new();
    let mut count = |args: &str| {
        let payload = Tmdb::extras(&mut host, &context("tmdb"), "videos", args).expect("参数");
        payload.matches(r#""key""#).count()
    };
    assert_eq!(count(r#"{"tmdb_id": 603}"#), 0);
    assert!(count(r#"{"tmdb_id": 603, "lang": "en-US"}"#) > 0);
    assert_eq!(count(r#"{"tmdb_id": 603, "lang": "zh-CN"}"#), 0);
}

#[test]
fn imdb_id_of_another_type_falls_through() {
    let mut host = FakeHost::new();
    let found = Tmdb::resolve(&mut host, &context("auto"), &full("The Matrix tt0133093"))
        .expect("上游正常");
    assert_eq!(picked(&found), Some(("movie", "603", true)));

    let mut host = FakeHost::new();
    host.answer_detail("tv", 1399, 200, "剧集");
    let folder = "[tmdbid=1399] tt0133093";
    let found = Tmdb::resolve(&mut host, &context("tmdb_tv"), &full(folder)).expect("上游正常");
    assert_eq!(picked(&found), Some(("tv", "1399", true)));
}

#[test]
fn stored_id_is_used_when_the_type_agrees() {
    let run = |movie: &str| {
        let mut host = FakeHost::new();
        host.answer_detail("movie", 42, 200, "已有");
        host.answer_search("movie", "Dune", &[]);
        let mut input = full("Dune");
        input.movie_json = Some(movie.to_string());
        let found = Tmdb::resolve(&mut host, &context("tmdb_movie"), &input).expect("上游正常");
        picked(&found).map(|(_, id, _)| id.to_string())
    };
    let used = Some("42".to_string());
    assert_eq!(run(r#"{"tmdb_id": 42, "tmdb_type": "movie"}"#), used);
    assert_eq!(run(r#"{"tmdb_id": "42", "tmdb_type": null}"#), used);
    assert_eq!(run(r#"{"tmdb_id": 42, "tmdb_type": "tv"}"#), None);
    assert_eq!(run(r#"{"tmdb_id": "abc"}"#), None);
}

#[test]
fn auto_decides_between_movie_and_tv() {
    let run = |folder: &str, movie: u16, tv: u16| {
        let mut host = FakeHost::new();
        host.answer_detail("movie", 7, movie, "电影");
        host.answer_detail("tv", 7, tv, "剧集");
        for kind in ["movie", "tv"] {
            host.answer_search(kind, "Alpha%20Beta", &[]);
        }
        let found = Tmdb::resolve(&mut host, &context("auto"), &full(folder)).expect("上游正常");
        let kind = picked(&found).map(|(kind, ..)| kind.to_string());
        let ids = host.keys().iter().filter(|k| k.contains("/7?")).count();
        (kind, ids)
    };
    let kind = |kind: &str| Some(kind.to_string());
    // 写明类型、或本地线索差 4 分以上：只查一种。
    assert_eq!(run("Alpha Beta tmdb-tv-7", 200, 200), (kind("tv"), 1));
    assert_eq!(
        run("Alpha Beta S01E02 [tmdbid=7]", 200, 200),
        (kind("tv"), 1)
    );
    assert_eq!(
        run("Alpha Beta (1999) [tmdbid=7]", 200, 404),
        (kind("movie"), 1)
    );
    // 线索弱：两种都查，都存在时偏向得分高的一方。
    assert_eq!(run("Alpha Beta [tmdbid=7]", 200, 200), (kind("movie"), 2));
    assert_eq!(run("Alpha Beta [tmdbid=7]", 404, 200), (kind("tv"), 2));
}

#[test]
fn title_search_relaxes_only_for_small_specific_results() {
    let run = |titles: &[(&str, &str)]| {
        let mut host = FakeHost::new();
        host.answer_search("movie", "Alpha%20Beta", titles);
        host.answer_detail("movie", 1, 200, "命中");
        let found = Tmdb::resolve(&mut host, &context("tmdb_movie"), &full("Alpha Beta"))
            .expect("上游正常");
        picked(&found).map(|(_, id, exact)| (id.to_string(), exact))
    };
    let hit = Some(("1".to_string(), false));
    assert_eq!(run(&[("Alpha Beta", "")]), hit);
    assert_eq!(run(&[("无关", ""), ("别的", "")]), hit);
    assert_eq!(run(&[("无关", ""), ("别的", ""), ("其他", "")]), None);
}

#[test]
fn title_search_retries_with_original_titles() {
    let mut host = FakeHost::new();
    let unrelated = [("无关", "Gamma Delta"), ("别的", ""), ("其他", "")];
    host.answer_search("movie", "Alpha%20Beta", &unrelated);
    host.answer_search("movie", "Gamma%20Delta", &[("Gamma Delta", "")]);
    host.answer_detail("movie", 1, 200, "命中");
    let mut input = full("Alpha Beta");
    input.mode = ResolveMode::TitleSearch;
    let found = Tmdb::resolve(&mut host, &context("tmdb_movie"), &input).expect("上游正常");
    assert_eq!(picked(&found), Some(("movie", "1", false)));
    assert_eq!(host.requests.len(), 3);
}

#[test]
fn collection_takes_the_first_result() {
    let mut host = FakeHost::new();
    let found = Tmdb::resolve(&mut host, &context("tmdb_collection"), &full("The Matrix"))
        .expect("上游正常");
    let found = found.expect("合集");
    assert_eq!(found.fields.source_id.as_deref(), Some("2344"));
    assert_eq!(found.fields.tmdb_id, None);
    assert!(!found.exact_match && !found.search_match_passed);
}
