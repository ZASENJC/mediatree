//! `fixtures/golden/bangumi_javdb` 中 Javdatabase 部分，上游来自录制回放。

mod support;

use plugin_javdatabase::page::{clean_text, parse_movie};
use plugin_javdatabase::plugin::Javdatabase;
use plugin_javdatabase::site::code_variants;
use plugin_support::json::{parse, Json};
use plugin_support::types::{ApplyFields, ResolveInput, ResolveMode, Scraper, Staff};
use serde_json::{json, Value};
use support::{context, golden, sha256, value, FakeHost};

fn staff(list: &[Staff]) -> Value {
    let row = |person: &Staff| {
        json!({
            "name": person.name, "role": person.role, "job": person.job,
            "department": person.department, "person-id": person.person_id,
            "profile-path": person.profile_path, "source": person.source,
        })
    };
    list.iter().map(row).collect()
}

fn wit_fields(fields: &ApplyFields) -> Value {
    json!({
        "title": fields.title, "original-title": fields.original_title,
        "overview": fields.overview, "actress": fields.actress,
        "release-date": fields.release_date, "duration": fields.duration,
        "javdb-url": fields.javdb_url, "javdb-score": fields.javdb_score,
        "javdb-likes": fields.javdb_likes, "javdb-thumbnails": fields.javdb_thumbnails,
        "cover-remote": fields.cover_remote, "backdrop-url": fields.backdrop_url,
        "tmdb-id": fields.tmdb_id, "tmdb-type": fields.tmdb_type,
        "tmdb-season": fields.tmdb_season, "tmdb-episode": fields.tmdb_episode,
        "episode-title": fields.episode_title, "episode-still": fields.episode_still,
        "scraper-source": fields.scraper_source, "source-id": fields.source_id,
        "bangumi-id": fields.bangumi_id, "javdb-id": fields.javdb_id,
        "scraper-raw": fields.scraper_raw,
        "cast": staff(&fields.cast), "crew": staff(&fields.crew),
        "genre": fields.genre, "keywords": fields.keywords, "studios": fields.studios,
        "tagline": fields.tagline, "status": fields.status,
        "content-rating": fields.content_rating,
    })
}

fn input(code: &str, movie: Option<Value>) -> ResolveInput {
    ResolveInput {
        mode: ResolveMode::Full,
        search_name: "忽略".to_string(),
        clean_title: None,
        code: code.to_string(),
        candidate_names: Vec::new(),
        movie_json: movie.map(|movie| movie.to_string()),
    }
}

/// 只有字母的变体不再直连系列页（DIFF-100），其余请求与金标相同。
fn requests(case: &Value) -> Vec<String> {
    let rows = case["requests"].as_array().expect("requests").iter();
    let urls = rows.map(|row| row["url"].as_str().expect("url"));
    urls.filter(|url| code(case) == "ZZZZ" || !url.ends_with("/movies/zzzz/"))
        .map(support::replay_key)
        .collect()
}

fn code(case: &Value) -> &str {
    let name = case["scenario"].as_str().expect("scenario");
    name.rsplit('.').next().expect("番号")
}

#[test]
fn searches() {
    let golden = golden("bangumi_javdb/javdb.search.json");
    for case in golden["scenarios"].as_array().expect("scenarios") {
        let mut host = FakeHost::new();
        let code = code(case);
        let found = Javdatabase::search(&mut host, &context(), code, None, 10).expect("上游正常");
        assert_eq!(host.keys(), requests(case), "{code}");
        assert_eq!(found.is_empty(), case["result"].is_null(), "{code}");
        if let Some(found) = found.first() {
            let mut raw: Value = serde_json::from_str(found.raw_json.as_deref().unwrap()).unwrap();
            raw.as_object_mut().unwrap().remove("source_id");
            assert_eq!(raw, case["result"]);
        }
    }
}

#[test]
fn candidates() {
    let golden = golden("bangumi_javdb/javdb.apply_fields.json");
    let case = &golden["candidate_case"];
    let mut host = FakeHost::new();
    let found = Javdatabase::search(&mut host, &context(), code(case), None, 10).expect("上游正常");
    assert_eq!(host.keys(), requests(case));
    let row = |found: &plugin_support::types::Candidate| {
        let raw: Value = serde_json::from_str(found.raw_json.as_deref().unwrap()).unwrap();
        let mut keys: Vec<&String> = raw.as_object().unwrap().keys().collect();
        keys.sort();
        json!({
            "source": found.source, "source_id": found.source_id, "title": found.title,
            "original_title": found.original_title, "year": found.year,
            "media_type": found.media_type, "poster_url": found.poster_url,
            "backdrop_url": found.backdrop_url, "overview": found.overview,
            "score": found.score, "raw_keys": keys,
        })
    };
    assert_eq!(found.iter().map(row).collect::<Value>(), case["result"]);
    let none = Javdatabase::search(&mut host, &context(), code(case), None, 0);
    assert_eq!(none, Ok(Vec::new()));
}

#[test]
fn details() {
    let golden = golden("bangumi_javdb/javdb.apply_fields.json");
    for case in golden["detail_cases"].as_array().expect("detail_cases") {
        let mut host = FakeHost::new();
        let fields =
            Javdatabase::detail(&mut host, &context(), code(case), None).expect("上游正常");
        assert_eq!(host.keys(), requests(case));
        let fields = fields.as_ref().map_or(Value::Null, wit_fields);
        assert_eq!(fields, case["apply_fields"]);
    }
}

/// 每种 `local_metadata` 是否放行。DIFF-115：不是 JSON 对象时 Python 抛异常，这里放行。
#[test]
fn explicit_code_gate() {
    let golden = golden("bangumi_javdb/applicability.json");
    let gate = &golden["gates"][2]["matrix"];
    for case in gate.as_array().expect("matrix") {
        let mut host = FakeHost::new();
        let movie = Some(case["movie"].clone()).filter(|movie| !movie.is_null());
        let resolved = Javdatabase::resolve(&mut host, &context(), &input("SSIS-001", movie))
            .expect("上游正常");
        let runs = case["full_scrape_would_run"] == true;
        assert_eq!(resolved.is_some(), runs, "{}", case["label"]);
        assert_eq!(host.requests.len(), if runs { 2 } else { 0 });
        if let Some(resolved) = resolved {
            assert!(resolved.exact_match && !resolved.search_match_passed);
        }
    }
}

/// 金标是写库前的字典，空值有 `""` 与 `null` 两种写法，这里都算空；键用下划线。
fn blank(value: Value) -> Value {
    match value {
        Value::Null => json!(""),
        Value::Array(items) => items.into_iter().map(blank).collect(),
        Value::Object(pairs) => {
            let pairs = pairs.into_iter();
            Value::Object(
                pairs
                    .map(|(k, v)| (k.replace('-', "_"), blank(v)))
                    .collect(),
            )
        }
        other => other,
    }
}

#[test]
fn full_scrapes() {
    let golden = golden("bangumi_javdb/javdb.full_scrape.json");
    for case in golden["scenarios"].as_array().expect("scenarios") {
        let name = case["scenario"].as_str().expect("scenario");
        let name = name.trim_start_matches("javdb.full_scrape.");
        let (code, metadata) = match name {
            "SSIS-001" | "ZZZZ-999" => (name, None),
            "gate.explicit_true" => ("SSIS-001", Some(json!(r#"{"jav_code_explicit": true}"#))),
            "gate.explicit_false" => ("SSIS-001", Some(json!(r#"{"jav_code_explicit": false}"#))),
            "gate.missing_key" => ("SSIS-001", Some(json!(r#"{"nfo": {"title": "x"}}"#))),
            "gate.not_a_bool" => ("SSIS-001", Some(json!(r#"{"jav_code_explicit": "yes"}"#))),
            "gate.corrupt_json" => ("SSIS-001", Some(json!("{not-json"))),
            "gate.dict_metadata" => ("SSIS-001", Some(json!({"jav_code_explicit": false}))),
            // DIFF-115：Python 在这里抛异常，整个文件夹刮削失败；这里放行。
            "gate.non_object_json" => ("SSIS-001", Some(json!("[]"))),
            other => panic!("新增用例 {other}"),
        };
        let movie = metadata.map(|metadata| json!({"local_metadata": metadata}));
        let mut host = FakeHost::new();
        let found = Javdatabase::resolve(&mut host, &context(), &input(code, movie));
        let found = found.expect("上游正常");
        if !case["raised"].is_null() {
            assert!(found.is_some(), "{name}");
            continue;
        }
        assert_eq!(host.keys(), requests(case), "{name}");
        assert_eq!(found.is_none(), case["returned_none"] == true, "{name}");
        let Some(found) = found else { continue };
        let mut fields = blank(wit_fields(&found.fields));
        fields["studios"] = json!(found.fields.studios.join(", "));
        let expected = blank(case["legacy"].clone());
        assert_eq!(expected["_exact_match"], found.exact_match);
        for (key, value) in fields.as_object().expect("字段") {
            let expected = expected.get(key).cloned().unwrap_or(json!(""));
            assert_eq!(value, &expected, "{name} {key}");
        }
    }
}

#[test]
fn metadata_ladder() {
    let golden = golden("metadata_orchestration/fixture_ladder.json");
    let rungs = golden["rungs"].as_array().expect("rungs").iter();
    let rungs = rungs.filter(|rung| rung["library_scraper"] == "javdatabase");
    let mut seen = 0;
    for rung in rungs {
        let mut host = FakeHost::new();
        let movie = json!({"local_metadata": rung["local_metadata"]});
        let input = input(rung["code"].as_str().expect("code"), Some(movie));
        let resolved = Javdatabase::resolve(&mut host, &context(), &input).expect("上游正常");
        let fields = resolved.map(|resolved| resolved.fields);
        let observed = &rung["observed"];
        let get = |pick: fn(&ApplyFields) -> &Option<String>| json!(fields.as_ref().map(pick));
        assert_eq!(get(|fields| &fields.title), observed["title"]);
        assert_eq!(get(|fields| &fields.javdb_id), observed["javdb_id"]);
        assert_eq!(get(|fields| &fields.source_id), observed["source_id"]);
        let hits = rung["replay"]["hits"].as_array().expect("hits").iter();
        let hits = hits.filter(|hit| {
            let hit = hit.as_str().unwrap();
            !hit.contains("/covers/") && !hit.ends_with("/movies/zzzz/")
        });
        assert_eq!(json!(host.keys()), hits.cloned().collect::<Value>());
        seen += 1;
    }
    assert_eq!(seen, 2);
}

#[test]
fn movie_page() {
    let golden = golden("bangumi_javdb/javdb.parse.json");
    let page = &golden["detail_page"];
    let body = support::Tape::load()
        .get("GET https://www.javdatabase.com/movies/ssis-001/")
        .expect("录制")
        .body;
    assert_eq!(sha256(&body), page["body_sha256"].as_str().unwrap());
    let html = String::from_utf8(body).expect("UTF-8");
    let url = page["parsed"]["javdb_url"].as_str().unwrap();
    assert_eq!(value(&parse_movie(&html, url)), page["parsed"]);
}

#[test]
fn text_and_variants() {
    let golden = golden("bangumi_javdb/javdb.pure.json");
    for case in golden["clean_html"]["corpus"].as_array().expect("corpus") {
        let input = case["input"].as_str().unwrap();
        assert_eq!(clean_text(input), case["javdb._clean_html_text"], "{input}");
    }
    for case in golden["variants"]["corpus"].as_array().expect("corpus") {
        let input = case["input"].as_str().unwrap();
        assert_eq!(json!(code_variants(input)), case["variants"], "{input}");
    }
}

/// 第二层缓存的字节与 Python 写进 `javdb_cache` 表的相同。
#[test]
fn caches() {
    let golden = golden("bangumi_javdb/javdb.cache.json");
    let cold = &golden["scenarios"][0];
    let row = &cold["rows"][0];
    let mut host = FakeHost::new();
    let first = Javdatabase::detail(&mut host, &context(), "SSIS-001", None);
    assert_eq!(host.keys(), requests(cold));
    let stored = host.cache["javdb_cache:SSIS-001"].clone();
    assert_eq!(json!(stored.len()), row["data_bytes"]);
    assert_eq!(json!(sha256(stored.as_bytes())), row["data_sha256"]);
    let copy = parse(&host.cache["javdb_search:code:SSIS-001"]).expect("JSON");
    assert_eq!(copy.get("source_id"), Some(&Json::str("SSIS-001")));
    assert!(host.ttls.iter().all(|ttl| *ttl == 24 * 60 * 60));

    assert_eq!(
        Javdatabase::detail(&mut host, &context(), " SSIS-001 ", None),
        first
    );
    host.cache.remove("javdb_search:code:SSIS-001");
    assert_eq!(
        Javdatabase::detail(&mut host, &context(), "SSIS-001", None),
        first
    );
    assert_eq!(host.requests.len(), 2, "两层缓存各自都能命中");

    let mut bypass = context();
    bypass.bypass_cache = true;
    assert_eq!(
        Javdatabase::detail(&mut host, &bypass, "SSIS-001", None),
        first
    );
    assert_eq!(host.requests.len(), 4);
}

/// DIFF-070：评分与票数保持 Python 的旧选择器，录制的真实页面上都是空。
#[test]
fn ratings_keep_the_old_selectors() {
    let tape = support::Tape::load();
    let is_page = |key: &&String| key.contains("javdatabase.com/") && !key.contains("/covers/");
    let mut checked = 0;
    for key in tape.keys().filter(is_page) {
        let html = String::from_utf8(tape.get(key).expect("录制").body).expect("UTF-8");
        let row = parse_movie(&html, "");
        for field in ["javdb_score", "javdb_likes"] {
            assert_eq!(row.truthy(field), None, "{key} {field}");
        }
        checked += 1;
    }
    assert_eq!(checked, 20);

    let old_page = "<img src='rating_on.png'><img src='rating_on.png'><img src='rating_half.png'>\
        <div id=\"post-ratings-1\"><div>( 1,234 votes )</div></div>";
    let row = value(&parse_movie(old_page, ""));
    assert_eq!(row["javdb_score"], 2.5);
    assert_eq!(row["javdb_likes"], 1234);
}
