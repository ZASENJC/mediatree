//! 降级链的取舍。页面与 `tools/golden/bangumi_javdb.py` 的合成页面逐字节相同。

mod support;

use plugin_javdatabase::fields::apply_fields;
use plugin_javdatabase::plugin::Javdatabase;
use plugin_support::json::Json;
use plugin_support::types::{InvalidInput, Scraper};
use serde_json::{json, Value};
use support::{context, golden, sha256, FakeHost};

fn movie_page(code: &str) -> String {
    let slug = code.to_lowercase().replace('-', "");
    let prefix = &slug[..2];
    format!(
        "<html><body><h1>{code} Synthetic Title</h1>\
         <p><b>DVD ID:</b> {code}</p>\
         <p><b>Release Date:</b> 2020-01-02</p>\
         <p><b>Runtime:</b> 120 Minutes</p>\
         <p><b>Studio:</b> Synthetic Studio</p>\
         <p><b>Director:</b> Synthetic Director</p>\
         <p><b>Series:</b> </p>\
         <p><b>Genre:</b> <a href='/genres/drama'>Drama</a></p>\
         <p><b>Idol:</b> <a href='/idols/a'>Idol A</a></p>\
         <div id=\"poster-container\">\
         <img src=\"https://www.javdatabase.com/covers/full/{prefix}/{slug}pl.webp\"></div>\
         <h4 class=\"subhead\">About {code} JAV Movie</h4>\
         <p>{code} is a synthetic JAV movie used only by the B5 golden generator, \
         long enough to clear the ten character minimum on the About block.</p>\
         </body></html>"
    )
}

fn search_page(cards: &[(&str, &str)]) -> String {
    let card = |(href, text): &(&str, &str)| {
        format!(
            "<div class=\"col-4\"><div class=\"card h-100 borderlesscard\">\
             <div class=\"card-body\"><p class=\"display-6 pcard\">\
             <a href=\"{href}\" class=\"cut-text\">{text}</a></p></div></div></div>"
        )
    };
    let cards: String = cards.iter().map(card).collect();
    format!("<html><body><h1>Search Results</h1><div class=\"row\">{cards}</div></body></html>")
}

/// 所有地址默认 404，搜索页默认没有卡片。
fn site(pages: &[(&str, u16, String)]) -> FakeHost {
    let mut host = FakeHost::new();
    let missing = format!("<h1>404</h1>{}", "<p>no such page</p>".repeat(400));
    for slug in ["abp-123", "abp123", "abp"] {
        host.answer(&format!("/movies/{slug}/"), 404, &missing);
    }
    for query in ["ABP-123", "ABP123", "ABP"] {
        host.answer(&search_path(query), 200, &search_page(&[]));
    }
    for (path, status, body) in pages {
        let path = if path.starts_with('/') {
            (*path).to_string()
        } else {
            search_path(path)
        };
        host.answer(&path, *status, body);
    }
    host
}

fn search_path(query: &str) -> String {
    format!("/?post_type=movies%2Cuncensored&s={query}")
}

fn golden_case(label: &str) -> Value {
    let golden = golden("bangumi_javdb/javdb.fuzzy.json");
    let cases = golden["cases"].as_array().expect("cases").clone();
    cases
        .into_iter()
        .find(|case| case["label"] == label)
        .unwrap_or_else(|| panic!("缺少 {label}"))
}

fn check(mut host: FakeHost, expected: &Value) {
    let label = &expected["label"];
    let fields = Javdatabase::detail(&mut host, &context(), "ABP-123", None);
    let urls = expected["requests"].as_array().unwrap().iter();
    let urls: Vec<String> = urls
        .map(|row| support::replay_key(row["url"].as_str().unwrap()))
        .collect();
    assert_eq!(host.keys(), urls, "{label}");
    let title = fields.as_ref().and_then(|fields| fields.title.clone());
    assert_eq!(json!(title), expected["result_title"], "{label}");
    let url = fields.and_then(|fields| fields.javdb_url);
    assert_eq!(json!(url), expected["result_javdb_url"], "{label}");
    for row in expected["cache_rows"].as_array().unwrap() {
        let key = format!("javdb_cache:{}", row["code"].as_str().unwrap());
        let stored = &host.cache[&key];
        assert_eq!(
            json!(sha256(stored.as_bytes())),
            row["data_sha256"],
            "{key}"
        );
    }
}

#[test]
fn golden_decisions() {
    let closest = [
        ("/movies/abp-121/", "ABP-121"),
        ("/movies/abp-125/", "ABP-125"),
        ("/movies/abp-124/", "ABP-124"),
    ];
    check(
        site(&[
            ("ABP123", 200, search_page(&closest)),
            ("/movies/abp-124/", 200, movie_page("ABP-124")),
        ]),
        &golden_case("closest-number"),
    );
    check(
        site(&[
            ("ABP123", 200, search_page(&closest[..2])),
            ("/movies/abp-121/", 200, movie_page("ABP-121")),
        ]),
        &golden_case("tie-keeps-first"),
    );
    let unnumbered = search_page(&[("/movies/nodigits/", "NO DIGITS HERE")]);
    check(
        site(&[("ABP123", 200, unnumbered)]),
        &golden_case("no-numeric-card-text"),
    );
    check(
        site(&[("ABP123", 500, String::new())]),
        &golden_case("fuzzy-search-5xx-aborts"),
    );
    let direct = format!(
        "{}<a href='/movies/abp123/'>self</a><!-- {}-->",
        movie_page("ABP123"),
        "pad ".repeat(1400)
    );
    check(
        site(&[("/movies/abp123/", 200, direct)]),
        &golden_case("fuzzy-direct-200-wins"),
    );
    let mut host = site(&[]);
    let row = r#"{"title": "VARIANT-CACHED", "javdb_url": "https://x/"}"#;
    host.cache.insert("javdb_cache:ABP123".into(), row.into());
    check(host, &golden_case("variant-cache-hit-copies-row"));
}

/// DIFF-071：绝对地址与相对地址等价；Python 在此永远查不到。
#[test]
fn absolute_links_match_like_relative_ones() {
    assert_eq!(
        golden_case("absolute-anchors-never-match")["returned_none"],
        true
    );
    let expected = golden_case("closest-number");
    for base in ["", "https://www.javdatabase.com", "http://javdatabase.com"] {
        let href = |slug: &str| format!("{base}/movies/{slug}/");
        let (near, far) = (href("abp-124"), href("abp-121"));
        let cards = [(near.as_str(), "ABP-124"), (far.as_str(), "ABP-121")];
        let host = site(&[
            ("ABP123", 200, search_page(&cards)),
            ("/movies/abp-124/", 200, movie_page("ABP-124")),
        ]);
        check(host, &expected);
    }
}

#[test]
fn unrelated_cards_and_links_are_ignored() {
    let cards = [
        ("https://www.javdatabase.com/movies/cb-124-2/", "CB-124"),
        ("https://www.javdatabase.com/idols/abp-122/", "ABP-122"),
        ("https://www.javdatabase.com/x/movies/abp-122/", "ABP-122"),
    ];
    let page = search_page(&cards);
    let host = site(&[
        ("ABP-123", 200, page.clone()),
        ("ABP123", 200, page.clone()),
        ("ABP", 200, page),
    ]);
    check(host, &golden_case("absolute-anchors-never-match"));
}

#[test]
fn first_search_prefers_the_exact_code() {
    let cards = [
        ("/movies/abp-122/", "ABP-122"),
        ("/movies/abp-123-2/", "abp-123 Uncensored"),
    ];
    for (cards, picked) in [(&cards[..], "abp-123-2"), (&cards[..1], "abp-122")] {
        let path = format!("/movies/{picked}/");
        let mut host = site(&[
            ("ABP-123", 200, search_page(cards)),
            (&path, 200, movie_page("ABP-123")),
        ]);
        let fields = Javdatabase::detail(&mut host, &context(), "ABP-123", None).expect("命中");
        let url = format!("https://www.javdatabase.com{path}");
        assert_eq!(fields.javdb_url, Some(url));
        assert_eq!(host.requests.len(), 2);
    }
}

#[test]
fn failures_are_logged_and_clear_the_cache() {
    let mut host = site(&[("ABP-123", 503, String::new())]);
    let key = "javdb_search:code:ABP-123";
    host.cache.insert(key.into(), "{}".into());
    assert_eq!(
        Javdatabase::detail(&mut host, &context(), "ABP-123", None),
        None
    );
    assert!(!host.cache.contains_key(key));
    assert_eq!(host.logs.len(), 1);
    assert!(host.logs[0].1.contains("status=503"));
    assert_eq!(Javdatabase::detail(&mut host, &context(), "  ", None), None);
    assert_eq!(host.requests.len(), 1);
}

#[test]
fn base_url_is_configurable() {
    let mut host = FakeHost::new();
    host.config
        .insert("javdb_base_url".into(), "https://mirror.example/".into());
    let page = search_page(&[("https://www.javdatabase.com/movies/abp-123/", "ABP-123")]);
    let mirror = |path: &str| support::replay_key(&format!("https://mirror.example{path}"));
    let search = mirror(&search_path("ABP-123"));
    host.synthetic.insert(search, (200, page));
    let movie = mirror("/movies/abp-123/");
    host.synthetic.insert(movie, (200, movie_page("ABP-123")));
    let fields = Javdatabase::detail(&mut host, &context(), "ABP-123", None).expect("命中");
    let url = "https://mirror.example/movies/abp-123/";
    assert_eq!(fields.javdb_url.as_deref(), Some(url));
}

/// 旧缓存里可能缺字段，回退顺序与 Python 相同。
#[test]
fn sparse_rows() {
    let row = |value: Value| plugin_support::json::parse(&value.to_string()).expect("JSON");
    assert_eq!(apply_fields(&row(json!({"dvd_id": "A-1"}))), None);
    let fields = apply_fields(&row(json!({
        "title": "T", "dvd_id": null, "source_id": "A-1", "cover_remote": "https://c/1.jpg",
        "javdb_comments": ["", "评论"], "actress": "甲、乙/ 丙，丁", "genre": "剧情,, 喜剧 ",
    })))
    .expect("字段");
    assert_eq!(fields.source_id.as_deref(), Some("A-1"));
    assert_eq!(fields.overview.as_deref(), Some("评论"));
    assert_eq!(fields.genre.as_deref(), Some("剧情, 喜剧"));
    assert_eq!(fields.cast.len(), 4);
    assert!(fields.crew.is_empty() && fields.studios.is_empty());
    assert_eq!(
        fields.scraper_raw.map(|raw| raw.contains("评论")),
        Some(true)
    );
    assert_eq!(Json::str("x").py_str(), "x");
}

#[test]
fn extras_are_not_supported() {
    let mut host = FakeHost::new();
    let result = Javdatabase::extras(&mut host, &context(), "images", "{}");
    assert_eq!(result, Err(InvalidInput("不支持的能力：images".into())));
}
