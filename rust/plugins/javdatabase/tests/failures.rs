//! DIFF-108：网站拦截或出错要报告给上层，不能当成“没有这部影片”。

mod support;

use plugin_javdatabase::plugin::Javdatabase;
use plugin_support::error::Error;
use plugin_support::types::{HttpResponse, ResolveInput, ResolveMode, Scraper};
use support::{context, FakeHost};

const KEY: &str = "javdb_search:code:SSIS-001";

fn reply(status: u16, headers: &[(&str, &str)], body: &str) -> Result<HttpResponse, String> {
    let headers = headers.iter().map(|(k, v)| (k.to_string(), v.to_string()));
    Ok(HttpResponse {
        status,
        headers: headers.collect(),
        body: body.as_bytes().to_vec(),
    })
}

/// 查找番号的三个接口；`Ok(true)` 表示有结果。
fn calls(host: &mut FakeHost) -> [Result<bool, Error>; 3] {
    let ctx = context();
    let input = ResolveInput {
        mode: ResolveMode::Full,
        search_name: "SSIS-001".to_string(),
        clean_title: None,
        code: String::new(),
        candidate_names: Vec::new(),
        movie_json: None,
    };
    [
        Javdatabase::search(host, &ctx, "SSIS-001", None, 5).map(|found| !found.is_empty()),
        Javdatabase::detail(host, &ctx, "SSIS-001", None).map(|found| found.is_some()),
        Javdatabase::resolve(host, &ctx, &input).map(|found| found.is_some()),
    ]
}

fn blocked() -> Error {
    let text = "Javdatabase 拒绝了访问，可能要求人机验证或限制了当前网络";
    Error::Blocked(text.to_string())
}

/// DIFF-108：被拦截、限流后只发一个请求；网站没有令牌，不能报成令牌错误。
#[test]
fn a_blocked_site_is_not_a_missing_movie() {
    let challenge = "<html><script>window._cf_chl_opt = {};</script></html>";
    for (outage, expected) in [
        (reply(403, &[], "Forbidden"), blocked()),
        (reply(401, &[], ""), blocked()),
        (reply(503, &[], challenge), blocked()),
        (reply(200, &[], challenge), blocked()),
        (reply(404, &[("CF-Mitigated", "challenge")], ""), blocked()),
        (
            reply(429, &[("Retry-After", "30")], ""),
            Error::RateLimited(30),
        ),
    ] {
        let mut host = FakeHost::new();
        host.cache.insert(KEY.into(), "{}".into());
        host.outage = Some(outage);
        for found in calls(&mut host) {
            assert_eq!(found, Err(expected.clone()));
        }
        assert_eq!((host.requests.len(), host.logs.len()), (3, 3));
        assert!(host.ttls.is_empty(), "失败不动缓存");
    }
}

/// DIFF-108
#[test]
fn site_errors_are_reported() {
    let upstream = |text: &str| Error::Upstream(text.to_string());
    for (outage, expected) in [
        (reply(500, &[], ""), upstream("Javdatabase 返回状态码 500")),
        (
            Err("请求失败：https://www.javdatabase.com/?s=SSIS-001".to_string()),
            upstream("无法连接 Javdatabase，或响应超时"),
        ),
    ] {
        let mut host = FakeHost::new();
        host.outage = Some(outage);
        for found in calls(&mut host) {
            assert_eq!(found, Err(expected.clone()));
        }
        assert!(host.ttls.is_empty());
        host.outage = None;
        assert_eq!(calls(&mut host), [Ok(true), Ok(true), Ok(true)], "恢复后");
    }
}

/// DIFF-108
#[test]
fn a_missing_movie_is_not_a_failure() {
    let mut host = FakeHost::new();
    host.outage = Some(reply(404, &[], "<h1>404</h1>"));
    assert_eq!(calls(&mut host), [Ok(false), Ok(false), Ok(false)]);
    assert!(host.logs.is_empty());
    host.requests.clear();
    let found = Javdatabase::detail(&mut host, &context(), "  ", None);
    assert_eq!(found, Ok(None));
    assert!(host.requests.is_empty());
}

/// DIFF-108：搜索页出错，直连仍能打开，照常返回并写缓存。
#[test]
fn the_direct_page_can_replace_a_failed_search() {
    let mut host = FakeHost::new();
    host.answer("/?post_type=movies%2Cuncensored&s=SSIS-001", 502, "");
    let found = Javdatabase::detail(&mut host, &context(), "SSIS-001", None);
    assert!(found.expect("有结果").is_some());
    assert_eq!(host.requests.len(), 2);
    assert!(host.cache.contains_key(KEY));
}
