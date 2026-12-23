//! DIFF-108：上游失败要报告给上层，不能当成“没有结果”。

mod support;

use plugin_bangumi::api::{detail_url, search_cache_key, search_url};
use plugin_bangumi::plugin::HttpResponse;
use plugin_bangumi::{BangumiScraper, ScrapeContext};
use plugin_support::error::Error;
use support::{FakeHost, Tape};

const SCRAPER: BangumiScraper = BangumiScraper;

fn context(bypass_cache: bool) -> ScrapeContext {
    ScrapeContext {
        scraper_name: "bangumi".to_string(),
        bypass_cache,
        library_root: String::new(),
        media_type_hint: None,
    }
}

fn reply(status: u16, headers: &[(&str, &str)], body: &str) -> Result<HttpResponse, String> {
    let headers = headers.iter().map(|(k, v)| (k.to_string(), v.to_string()));
    Ok(HttpResponse {
        status,
        headers: headers.collect(),
        body: body.as_bytes().to_vec(),
    })
}

/// 会联网的三个接口；`Ok(true)` 表示有结果。
fn calls(host: &mut FakeHost, ctx: &ScrapeContext) -> [Result<bool, Error>; 3] {
    let found = SCRAPER.search(host, ctx, "Dune", None, 5);
    let detail = SCRAPER.detail(host, ctx, "8", None);
    let resolved = SCRAPER.resolve(host, ctx, "Sousou no Frieren", "");
    [
        found.map(|found| !found.is_empty()),
        detail.map(|found| found.is_some()),
        resolved.map(|found| found.is_some()),
    ]
}

/// DIFF-108
#[test]
fn upstream_failures_are_reported() {
    let tape = Tape::load();
    let upstream = |text: &str| Error::Upstream(text.to_string());
    let blocked = "Bangumi 拒绝了访问，可能要求人机验证或限制了当前网络";
    let blocked = Error::Blocked(blocked.to_string());
    for (outage, expected) in [
        (reply(401, &[], "{}"), blocked.clone()),
        (reply(403, &[], "{}"), blocked),
        (
            reply(429, &[("Retry-After", "9")], "{}"),
            Error::RateLimited(9),
        ),
        (reply(502, &[], ""), upstream("Bangumi 返回状态码 502")),
        (
            reply(200, &[], "<html>"),
            upstream("Bangumi 返回的数据无法识别"),
        ),
        (
            reply(200, &[], "[]"),
            upstream("Bangumi 返回的数据无法识别"),
        ),
        (
            Err("请求失败：https://api.bgm.tv/v0/subjects/8".to_string()),
            upstream("无法连接 Bangumi，或响应超时"),
        ),
    ] {
        let mut host = FakeHost::new(&tape);
        let key = search_cache_key("Dune", None);
        host.seed_cache(&key, "old");
        host.outage = Some(outage);
        assert!(calls(&mut host, &context(true))
            .iter()
            .all(|found| found.as_ref() == Err(&expected)));
        assert_eq!(host.cache_get_raw(&key), Some("old"), "旧缓存留着");
        assert_eq!(host.cache_len(), 1);
        if !matches!(expected, Error::Upstream(_)) {
            assert_eq!(host.requests.len(), 3, "被拒绝后不再试其余搜索词");
        }
        host.outage = None;
        let recovered = calls(&mut host, &context(true));
        assert_eq!(recovered, [Ok(true), Ok(true), Ok(true)]);
    }
}

/// DIFF-108
#[test]
fn missing_entries_are_not_failures() {
    let tape = Tape::load();
    let mut host = FakeHost::new(&tape);
    host.outage = Some(reply(404, &[], "{}"));
    let found = calls(&mut host, &context(false));
    assert_eq!(found, [Ok(false), Ok(false), Ok(false)]);
    assert_eq!(host.cache_len(), 0);
}

/// DIFF-108：部分搜索失败，后面仍找到结果就返回结果。
#[test]
fn later_results_outweigh_earlier_failures() {
    let tape = Tape::load();
    let resolve = |untyped: u16, detail: u16| {
        let mut host = FakeHost::new(&tape);
        let name = "Alpha Beta";
        let hit = r#"{"list": [{"id": 7, "type": 6, "name": "Alpha Beta"}]}"#;
        let subject = r#"{"id": 7, "type": 6, "name": "Alpha Beta"}"#;
        for query in ["alpha beta", name] {
            host.add_synthetic(&search_url(query, None), untyped, r#"{"list": []}"#);
            host.add_synthetic(&search_url(query, Some("6")), 200, hit);
        }
        host.add_synthetic(&detail_url("7"), detail, subject);
        let found = SCRAPER.resolve(&mut host, &context(false), name, "");
        (found.map(|found| found.is_some()), host.requests.len())
    };
    let status = |status: u16| Error::Upstream(format!("Bangumi 返回状态码 {status}"));
    assert_eq!(resolve(200, 200), (Ok(true), 3));
    assert_eq!(resolve(500, 200), (Ok(true), 3));
    assert_eq!(resolve(500, 404), (Err(status(500)), 3));
    assert_eq!(resolve(200, 503), (Err(status(503)), 3));
    assert_eq!(resolve(429, 200), (Err(Error::RateLimited(60)), 1));
}

/// DIFF-108：指定的条目没查成就报错，不改用搜索结果。
#[test]
fn a_failed_id_is_not_replaced_by_a_search() {
    let tape = Tape::load();
    let mut host = FakeHost::new(&tape);
    host.add_synthetic(&detail_url("8"), 503, "{}");
    let found = SCRAPER.detail(&mut host, &context(false), "8", None);
    let expected = "Bangumi 返回状态码 503".to_string();
    assert_eq!(found, Err(Error::Upstream(expected)));
    assert_eq!(host.requests.len(), 1);
}
