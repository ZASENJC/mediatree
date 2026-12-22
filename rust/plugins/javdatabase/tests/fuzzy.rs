//! 降级链的取舍。页面与 `tools/golden/bangumi_javdb.py` 的合成页面逐字节相同。

mod support;

use plugin_javdatabase::fields::apply_fields;
use plugin_javdatabase::page::card_for_code;
use plugin_javdatabase::plugin::Javdatabase;
use plugin_support::error::Error;
use plugin_support::json::Json;
use plugin_support::types::Scraper;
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

fn urls(host: &FakeHost) -> Vec<String> {
    let short = |key: &String| key.replace("GET https://www.javdatabase.com", "");
    host.keys().iter().map(short).collect()
}

fn javdb_url(host: &mut FakeHost, code: &str) -> Option<String> {
    let fields = Javdatabase::detail(host, &context(), code, None).expect("上游正常");
    fields?.javdb_url
}

/// 番号不变的两种情况与金标相同。DIFF-108：Python 遇到 500 就放弃并返回空，
/// 这里继续试剩下的 `ABP`，最后报告错误。
#[test]
fn golden_decisions() {
    let direct = format!(
        "{}<a href='/movies/abp123/'>self</a><!-- {}-->",
        movie_page("ABP123"),
        "pad ".repeat(1400)
    );
    let golden = golden("bangumi_javdb/javdb.fuzzy.json");
    let mut checked = 0;
    for case in golden["cases"].as_array().expect("cases") {
        let mut host = match case["label"].as_str().expect("label") {
            "fuzzy-search-5xx-aborts" => site(&[("ABP123", 500, String::new())]),
            "fuzzy-direct-200-wins" => site(&[("/movies/abp123/", 200, direct.clone())]),
            _ => continue,
        };
        let failed = case["label"] == "fuzzy-search-5xx-aborts";
        let found = Javdatabase::detail(&mut host, &context(), "ABP-123", None);
        let requests = case["requests"].as_array().unwrap().iter();
        let mut requests: Vec<String> = requests
            .map(|row| support::replay_key(row["url"].as_str().unwrap()))
            .collect();
        if failed {
            let last = format!("https://www.javdatabase.com{}", search_path("ABP"));
            requests.push(support::replay_key(&last));
            let expected = "Javdatabase 返回状态码 500".to_string();
            assert_eq!(found, Err(Error::Upstream(expected)));
        }
        assert_eq!(host.keys(), requests);
        let title = found.unwrap_or_default().and_then(|fields| fields.title);
        assert_eq!(json!(title), case["result_title"]);
        for row in case["cache_rows"].as_array().unwrap() {
            let key = format!("javdb_cache:{}", row["code"].as_str().unwrap());
            let stored = &host.cache[&key];
            assert_eq!(json!(sha256(stored.as_bytes())), row["data_sha256"]);
        }
        checked += 1;
    }
    assert_eq!(checked, 2);
}

/// DIFF-100：Python 会取编号最接近的卡片，这里视为没找到。
#[test]
fn neighbouring_numbers_are_not_the_movie() {
    let cards = [
        ("/movies/abp-121/", "ABP-121"),
        ("/movies/abp-124/", "ABP-124"),
        ("/movies/abp-12/", "ABP-12"),
        ("/movies/abp-1230/", "ABP-1230"),
        ("/movies/cb-123/", "CB-123"),
        ("/movies/nodigits/", "NO DIGITS HERE"),
        ("/idols/abp-123/", "ABP-123"),
    ];
    let page = search_page(&cards);
    let mut host = site(&[
        ("ABP-123", 200, page.clone()),
        ("ABP123", 200, page.clone()),
        ("ABP", 200, page),
    ]);
    assert_eq!(javdb_url(&mut host, "ABP-123"), None);
    let expected = [
        &search_path("ABP-123"),
        "/movies/abp-123/",
        "/movies/abp123/",
        &search_path("ABP123"),
        &search_path("ABP"),
    ];
    assert_eq!(urls(&host), expected, "系列页不直连");
    assert!(host.cache.is_empty());
}

/// DIFF-108：搜索出错后，别处找到的必须是同一番号，否则仍然报错。
#[test]
fn a_failed_search_is_only_replaced_by_the_same_code() {
    for (code, accepted) in [("ABP-123", true), ("ABP-124", false)] {
        let mut host = site(&[
            ("ABP-123", 502, String::new()),
            ("ABP123", 200, search_page(&[("/movies/x/", "ABP-123")])),
            ("/movies/x/", 200, movie_page(code)),
        ]);
        let found = Javdatabase::detail(&mut host, &context(), "ABP-123", None);
        let failed = Err(Error::Upstream("Javdatabase 返回状态码 502".to_string()));
        assert_eq!(found.is_ok(), accepted, "{code}");
        assert_eq!(found == failed, !accepted, "{code}");
    }
}

/// DIFF-071：绝对链接与相对链接等价，只有 `/movies/…` 算影片。
#[test]
fn absolute_links_work_like_relative_ones() {
    for base in ["", "https://www.javdatabase.com", "http://javdatabase.com"] {
        let link = format!("{base}/movies/some-slug/");
        let mut host = site(&[
            ("ABP123", 200, search_page(&[(link.as_str(), "ABP-123")])),
            ("/movies/some-slug/", 200, movie_page("ABP-123")),
        ]);
        let url = javdb_url(&mut host, "ABP-123").expect("命中");
        assert_eq!(url, "https://www.javdatabase.com/movies/some-slug/");
    }
    for link in [
        "https://www.javdatabase.com/idols/abp-123/",
        "https://x.example/?to=/movies/a/",
    ] {
        let mut host = site(&[("ABP123", 200, search_page(&[(link, "ABP-123")]))]);
        assert_eq!(javdb_url(&mut host, "ABP-123"), None, "{link}");
    }
    let key = "GET https://www.javdatabase.com/?post_type=movies%2Cuncensored&s=SSIS-001";
    let page = support::Tape::load().get(key).expect("录制").body;
    let page = String::from_utf8(page).expect("UTF-8");
    assert!(page.contains("href=\"https://www.javdatabase.com/movies/ssis-001/"));
    let card = card_for_code(&page, "SSIS-001").expect("卡片");
    assert_eq!(card.path.trim_end_matches('/'), "/movies/ssis-001");
}

/// DIFF-100：站点的写法可以不同，前导零、没有连字符、大小写都算同一番号。
#[test]
fn other_spellings_are_the_same_movie() {
    for text in ["ABP-123", "abp123", "ABP-00123", "ABP00123"] {
        for query in ["ABP-123", "ABP123", "ABP"] {
            let cards = [
                ("/movies/abp-124/", "ABP-124"),
                ("/movies/some-slug/", text),
            ];
            let mut host = site(&[
                (query, 200, search_page(&cards)),
                ("/movies/some-slug/", 200, movie_page(text)),
            ]);
            let url = javdb_url(&mut host, "ABP-123").expect("命中");
            assert_eq!(url, "https://www.javdatabase.com/movies/some-slug/");
        }
    }
}

#[test]
fn series_names_may_contain_digits() {
    let cards = [
        ("/movies/t28-12/", "T28-12"),
        ("/movies/t-28123/", "T281-23"),
        ("/movies/t28-123/", "T28-123"),
    ];
    let mut host = FakeHost::new();
    host.answer(&search_path("T28-123"), 200, &search_page(&cards));
    host.answer("/movies/t28-123/", 200, &movie_page("T28-123"));
    assert!(javdb_url(&mut host, "T28-123").is_some());

    let mut host = FakeHost::new();
    host.answer(&search_path("T28-123"), 200, &search_page(&cards[..2]));
    host.answer(&search_path("T28123"), 200, &search_page(&cards[..2]));
    host.answer("/movies/t28-123/", 404, "");
    host.answer("/movies/t28123/", 404, "");
    assert_eq!(javdb_url(&mut host, "T28-123"), None);
}

/// 直连与卡片指向的页面都以页面自己的番号为准。
#[test]
fn pages_are_checked_against_the_code() {
    let padding = "<p>pad</p>".repeat(600);
    let other = format!("{}{padding}", movie_page("ABP-124"));
    let titled = format!("<h1>ABP-123 片名</h1>{padding}");
    let untitled = format!("<h1>Movies</h1>{padding}");
    for (page, accepted) in [(&other, false), (&titled, true), (&untitled, false)] {
        let mut host = site(&[("/movies/abp-123/", 200, page.clone())]);
        assert_eq!(javdb_url(&mut host, "ABP-123").is_some(), accepted);
        let card = search_page(&[("/movies/x/", "ABP-123")]);
        let mut host = site(&[("ABP-123", 200, card), ("/movies/x/", 200, page.clone())]);
        assert_eq!(javdb_url(&mut host, "ABP-123").is_some(), accepted);
    }
}

/// 每次搜索都有卡片、打开后却是别的番号，这时请求最多。即使每个都拖到超时前才回应，
/// 加上等上一次查找的间隔，也在调用时限之内。
#[test]
fn the_longest_lookup_fits_the_call_timeout() {
    let card = search_page(&[("/movies/x/", "ABP-123")]);
    let mut host = site(&[
        ("ABP-123", 200, card.clone()),
        ("ABP123", 200, card.clone()),
        ("ABP", 200, card),
        ("/movies/x/", 200, movie_page("ABP-124")),
    ]);
    assert_eq!(javdb_url(&mut host, "ABP-123"), None);
    assert_eq!(host.requests.len(), 8);

    let manifest: Value = serde_json::from_str(include_str!("../plugin.json")).expect("清单");
    let waiting: u32 = host.requests.iter().map(|request| request.timeout_ms).sum();
    let interval = manifest["net"]["min_interval_ms"].as_u64().expect("间隔");
    let recorded = support::golden("bangumi_javdb/rate_limit.json");
    assert_eq!(recorded["value"], interval as f64 / 1000.0);
    let limit = manifest["resources"]["call_timeout_ms"]
        .as_u64()
        .expect("时限");
    assert!(interval + u64::from(waiting) < limit);
    assert_eq!(manifest["resources"]["max_concurrency"], 1);
}

/// 录制的 `/movies/abp/` 返回 200，但它是系列页。
#[test]
fn a_recorded_series_page_is_not_a_movie() {
    let tape = support::Tape::load();
    for series in ["snis", "abp"] {
        let key = format!("GET https://www.javdatabase.com/movies/{series}/");
        let page = String::from_utf8(tape.get(&key).expect("录制").body).expect("UTF-8");
        assert!(page.chars().count() > 5000);
        let mut host = site(&[("/movies/abp-123/", 200, page)]);
        assert_eq!(javdb_url(&mut host, "ABP-123"), None);
    }
}

#[test]
fn cached_rows_are_checked_too() {
    let row = |dvd_id: &str| json!({"title": "缓存", "javdb_url": "https://x/", "dvd_id": dvd_id});
    for (dvd_id, hit) in [("ABP-00123", true), ("ABP-124", false)] {
        for key in [
            "javdb_cache:ABP123",
            "javdb_cache:ABP-123",
            "javdb_search:code:ABP-123",
        ] {
            let mut host = site(&[]);
            host.cache.insert(key.into(), row(dvd_id).to_string());
            let found = javdb_url(&mut host, "ABP-123");
            assert_eq!(found.is_some(), hit, "{key} {dvd_id}");
            assert_eq!(host.cache.contains_key(key), hit, "{key} {dvd_id}");
        }
    }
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
    let fields = Javdatabase::detail(&mut host, &context(), "ABP-123", None).expect("上游正常");
    let fields = fields.expect("命中");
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
    assert_eq!(
        result,
        Err(Error::InvalidInput("不支持的能力：images".into()))
    );
}
