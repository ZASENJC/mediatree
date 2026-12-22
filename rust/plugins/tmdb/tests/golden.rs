//! `fixtures/golden/tmdb` 与相关 metadata 金标，上游来自录制回放。

mod support;

use mt_naming::{build_search_queries, clean_search_title, is_season_folder};
use plugin_support::json::{parse, Json};
use plugin_support::types::{ApplyFields, ResolveInput, ResolveMode, Scraper, Staff};
use plugin_tmdb::plugin::Tmdb;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use support::{context, golden, sha256, value, FakeHost};

fn staff(list: &[Staff]) -> Value {
    let text = |value: &Option<String>| value.clone().unwrap_or_default();
    let rows = list.iter().map(|person| {
        json!({
            "name": person.name,
            "role": text(&person.role),
            "job": text(&person.job),
            "department": text(&person.department),
            "person_id": text(&person.person_id),
            "profile_path": text(&person.profile_path),
            "source": text(&person.source),
        })
    });
    rows.collect()
}

/// 金标是写库前的字典：空值写作 `""`，`scraper_raw` 只存长度与摘要。
fn legacy(fields: &ApplyFields, template: &Value) -> Value {
    let raw = fields.scraper_raw.as_deref().expect("scraper-raw");
    let extra = |key: &str| value(&parse(raw).expect("raw").field(key));
    let studios = Some(fields.studios.join(", "));
    let mut row = json!({
        "title": fields.title, "original_title": fields.original_title,
        "overview": fields.overview, "actress": fields.actress,
        "release_date": fields.release_date, "duration": fields.duration,
        "javdb_url": fields.javdb_url, "javdb_score": fields.javdb_score,
        "javdb_likes": fields.javdb_likes, "javdb_thumbnails": fields.javdb_thumbnails,
        "cover_remote": fields.cover_remote, "backdrop_url": fields.backdrop_url,
        "tmdb_id": fields.tmdb_id, "tmdb_type": fields.tmdb_type,
        "tmdb_season": fields.tmdb_season, "tmdb_episode": fields.tmdb_episode,
        "episode_title": fields.episode_title, "episode_still": fields.episode_still,
        "scraper_source": fields.scraper_source, "source_id": fields.source_id,
        "bangumi_id": fields.bangumi_id, "javdb_id": fields.javdb_id,
        "cast": staff(&fields.cast), "crew": staff(&fields.crew),
        "genre": fields.genre, "keywords": fields.keywords, "studios": studios,
        "tagline": fields.tagline, "status": fields.status,
        "content_rating": fields.content_rating,
        "scraper_raw": {
            "head": "", "length": raw.chars().count(), "sha256": sha256(raw.as_bytes()),
        },
        "imdb_id": extra("imdb_id"), "seasons": extra("seasons"),
        "_exact_match": template["_exact_match"],
        "_search_match_passed": template["_search_match_passed"],
    });
    for (key, value) in row.as_object_mut().expect("对象") {
        if value.is_null() && template[key].is_string() {
            *value = json!("");
        }
        if key == "seasons" && value.is_null() {
            *value = json!([]);
        }
    }
    row
}

#[test]
fn details() {
    let golden = golden("tmdb/tmdb.detail.json");
    for case in golden["cases"].as_array().expect("cases") {
        let (kind, id) = match case["case"].as_str().expect("case") {
            "movie_603_exact" => ("tmdb_movie", "603"),
            "tv_1399_exact" => ("tmdb_tv", "1399"),
            "movie_404" => ("tmdb_movie", "999999999"),
            other => panic!("新增用例 {other}"),
        };
        let mut host = FakeHost::new();
        let fields = Tmdb::detail(&mut host, &context(kind), id, None).expect("上游正常");
        if kind == "tmdb_movie" && id == "999999999" {
            assert_eq!(fields, None);
            assert!(host.logs.is_empty(), "404 不算异常");
            assert!(host.cache.is_empty());
            continue;
        }
        let expected = &case["apply_fields"];
        assert_eq!(&legacy(&fields.expect("详情"), expected), expected, "{id}");
    }
}

#[test]
fn collection() {
    let golden = golden("tmdb/tmdb.collection.json");
    let mut host = FakeHost::new();
    let ctx = context("tmdb_collection");
    let fields = Tmdb::detail(&mut host, &ctx, "2344", None).expect("上游正常");
    let fields = fields.expect("合集");
    assert_eq!(
        legacy(&fields, &golden["apply_fields"]),
        golden["apply_fields"]
    );
    let raw = parse(fields.scraper_raw.as_deref().expect("raw")).expect("raw");
    let parts = raw.get("parts").and_then(Json::as_array).expect("parts");
    assert_eq!(golden["part_count"], parts.len());
    let head = golden["parts_head"].as_array().expect("parts_head");
    for (part, expected) in parts.iter().zip(head) {
        for (key, expected) in expected.as_object().expect("part") {
            assert_eq!(&value(&part.field(key)), expected, "{key}");
        }
    }
    let found = Tmdb::search(&mut host, &ctx, "The Matrix", None, 10).expect("上游正常");
    assert_eq!(found[0].source, "tmdb_collection");
    assert_eq!(found[0].source_id, "2344");
}

/// 每个样本文件夹推出的第一个搜索词都有电影和剧集两份录制。
#[test]
fn folder_queries_are_recorded() {
    let golden = golden("tmdb/tmdb.a4_query_hitrate.json");
    let path = support::repo_root().join("fixtures/media/MANIFEST.json");
    let manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(path).expect("清单")).expect("JSON");
    let files = manifest["coverage"]["encode:h264+aac"].as_array();
    let mut folders = BTreeMap::new();
    for file in files.expect("样本") {
        let mut parts = file.as_str().expect("路径").rsplit('/').skip(1);
        let folder = parts.next().unwrap_or_default();
        let parent = parts.next().filter(|_| is_season_folder(folder));
        folders.insert(folder, parent.unwrap_or(folder));
    }
    assert_eq!(golden["folders"], folders.len());
    let mut host = FakeHost::new();
    let mut hits = 0;
    for (folder, name) in folders {
        let clean = clean_search_title(&[name, name, folder]);
        let queries = build_search_queries(&[&clean, name, folder]);
        // `sp` 这类名字清洗后是空的，不会发请求。
        let query = queries.first().unwrap_or(&clean);
        for kind in ["tmdb_movie", "tmdb_tv"] {
            Tmdb::search(&mut host, &context(kind), query, None, 5).expect(query);
            hits += 1;
        }
    }
    assert_eq!(golden["hits"], hits);
}

#[test]
fn searches() {
    let golden = golden("tmdb/tmdb.search.json");
    for case in golden["cases"].as_array().expect("cases") {
        let mut host = FakeHost::new();
        let scraper = format!("tmdb_{}", case["media_type"].as_str().expect("类型"));
        let query = case["query"].as_str().expect("query");
        let found = Tmdb::search(
            &mut host,
            &context(&scraper),
            &format!(" {query} "),
            None,
            10,
        )
        .expect("上游正常");
        let expected = case["results"].as_array().expect("results");
        assert_eq!(found.len(), expected.len());
        for (candidate, expected) in found.iter().zip(expected) {
            let raw: Value =
                serde_json::from_str(candidate.raw_json.as_deref().expect("raw")).expect("raw");
            for (key, expected) in expected.as_object().expect("行") {
                assert_eq!(&raw[key], expected, "{key}");
            }
            assert_eq!(json!(candidate.title), expected["title"]);
            assert_eq!(json!(candidate.score), expected["score"]);
        }
        let limited =
            Tmdb::search(&mut host, &context(&scraper), query, None, 1).expect("上游正常");
        assert_eq!(limited.len(), 1);
        assert_eq!(host.requests.len(), 1, "第二次命中缓存");
    }
    let mut host = FakeHost::new();
    for query in ["", "  "] {
        let found = Tmdb::search(&mut host, &context("tmdb_movie"), query, None, 10);
        assert_eq!(found, Ok(Vec::new()));
    }
    assert!(host.requests.is_empty());
}

/// 金标对大列表只存数量、前几条和语言分布。
fn check_images(expected: &Value, payload: &Value) {
    for (name, summary) in expected.as_object().expect("图片") {
        if name == "keys" || name == "empty" {
            continue;
        }
        let items = payload[name].as_array().expect("列表");
        assert_eq!(summary["count"], items.len());
        assert_eq!(
            summary["head"],
            json!(items.iter().take(2).collect::<Vec<_>>())
        );
        let mut languages: BTreeMap<String, usize> = BTreeMap::new();
        for item in items {
            let language = item["language"].as_str().unwrap_or("null");
            *languages.entry(language.to_string()).or_default() += 1;
        }
        assert_eq!(summary["languages"], json!(languages));
    }
}

fn check_extras(kind: &str, expected: &Value, payload: &Value) {
    let head = |key: &str, count: usize| -> Value {
        let items = payload[key].as_array().expect("列表");
        items.iter().take(count).cloned().collect()
    };
    let len = |key: &str| payload[key].as_array().expect("列表").len();
    match kind {
        "images" | "person-images" | "season-images" | "episode-images" => {
            check_images(expected, payload);
        }
        "videos" => assert_eq!(expected["results"], payload["results"]),
        "person" => assert_eq!(expected, payload),
        "person-credits" => {
            assert_eq!(expected["cast_count"], len("cast"));
            assert_eq!(expected["crew_count"], len("crew"));
            assert_eq!(expected["cast_head"], head("cast", 3));
            assert_eq!(expected["crew_head"], head("crew", 3));
        }
        "reviews" => {
            for key in ["page", "total_pages", "total_results"] {
                assert_eq!(expected[key], payload[key]);
            }
            assert_eq!(expected["review_count"], len("results"));
            assert_eq!(expected["review_head"], head("results", 1));
        }
        "keywords" => {
            assert_eq!(expected["count"], len("keywords"));
            assert_eq!(expected["keywords"], head("keywords", 10));
        }
        "release-dates" => {
            assert_eq!(expected["country_count"], len("results"));
            let results = payload["results"].as_array().expect("results");
            let us = results.iter().find(|row| row["iso_3166_1"] == "US");
            assert_eq!(&expected["us"], us.expect("US"));
        }
        other => panic!("新增能力 {other}"),
    }
    if expected["keys"].is_array() {
        let mut keys: Vec<&String> = payload.as_object().expect("对象").keys().collect();
        keys.sort();
        assert_eq!(expected["keys"], json!(keys));
    }
}

#[test]
fn passthrough() {
    let golden = golden("tmdb/tmdb.extras.json");
    for case in golden["results"].as_array().expect("results") {
        let kind = case["kind"].as_str().expect("kind");
        let mut host = FakeHost::new();
        let call = |host: &mut FakeHost| {
            let text = Tmdb::extras(host, &context("tmdb"), kind, &case["args"].to_string());
            serde_json::from_str::<Value>(&text.expect("参数有效")).expect("JSON")
        };
        let payload = call(&mut host);
        check_extras(kind, &case["response"], &payload);
        assert_eq!(call(&mut host), payload);
        assert_eq!(host.requests.len(), 1, "第二次命中缓存");
    }
    let mut host = FakeHost::new();
    for case in golden["invalid_media_type_guards"]
        .as_array()
        .expect("guards")
    {
        let args = json!({"tmdb_id": 603, "media_type": case["media_type"]}).to_string();
        let kind = case["kind"].as_str().expect("kind");
        let payload = Tmdb::extras(&mut host, &context("tmdb"), kind, &args);
        assert_eq!(payload.as_deref(), Ok("null"));
    }
    assert!(host.requests.is_empty());
}

#[test]
fn passthrough_arguments() {
    let mut host = FakeHost::new();
    let mut call = |kind: &str, args: &str| Tmdb::extras(&mut host, &context("tmdb"), kind, args);
    let english = r#"{"tmdb_id": "603", "lang": "en-US"}"#;
    let videos = call("videos", english).expect("videos");
    assert!(videos.contains(r#""site": "YouTube""#));
    for (kind, args) in [
        ("posters", "{}"),
        ("images", "{}"),
        ("images", "not json"),
        ("person", r#"{"person_id": "x"}"#),
        ("reviews", r#"{"tmdb_id": 1, "page": "x"}"#),
        ("search-backdrops", r#"{"results": 1}"#),
    ] {
        assert!(call(kind, args).is_err(), "{kind} {args}");
    }
}

#[test]
fn search_backdrops() {
    let golden = golden("metadata_manual/backdrops.json");
    let cases = golden.as_array().expect("cases");
    let case = cases
        .iter()
        .find(|case| case["case"] == "backdrop_search_deduplicates")
        .expect("用例");
    let mut host = FakeHost::new();
    let args = case["request"]["json"].to_string();
    let payload =
        Tmdb::extras(&mut host, &context("tmdb"), "search-backdrops", &args).expect("参数");
    let payload: Value = serde_json::from_str(&payload).expect("JSON");
    assert_eq!(payload, case["response"]["json"]["backdrops"]);
}

/// 文件夹页按语言（中文在前）和面积排队，插件必须给全 Logo 的语言与尺寸。
#[test]
fn logo_queue() {
    let golden = golden("tmdb/tmdb.logo.json");
    for (case, id, media_type) in [("movie_603", 603, "movie"), ("tv_1399", 1399, "tv")] {
        let args = json!({"tmdb_id": id, "media_type": media_type}).to_string();
        let payload = Tmdb::extras(&mut FakeHost::new(), &context("tmdb"), "images", &args);
        let payload: Value = serde_json::from_str(&payload.expect("参数")).expect("JSON");
        let logos = payload["logos"].as_array().expect("logos");
        assert_eq!(golden[case]["logo_count"], logos.len());
        let priority = |logo: &Value| match logo["language"].as_str() {
            Some("zh") => 0,
            _ => 1,
        };
        let area = |logo: &Value| logo["width"].as_i64().zip(logo["height"].as_i64());
        let mut queue: Vec<&Value> = logos.iter().collect();
        queue.sort_by_key(|logo| (priority(logo), area(logo).map_or(0, |(w, h)| -w * h)));
        assert_eq!(golden[case]["queue"], json!(queue));
    }
}

#[test]
fn seasons_and_episodes() {
    let golden = golden("tmdb/tmdb.season.json");
    let mut host = FakeHost::new();
    let mut call = |kind: &str, args: Value| -> Value {
        let text =
            Tmdb::extras(&mut host, &context("tmdb"), kind, &args.to_string()).expect("参数");
        serde_json::from_str(&text).expect("JSON")
    };
    let mut season = call("season", json!({"series_id": 1399, "season_num": 1}));
    for episode in season["episodes"].as_array_mut().expect("episodes") {
        let episode = episode.as_object_mut().expect("episode");
        let overview = episode.remove("overview").expect("overview");
        let length = overview.as_str().expect("文本").chars().count();
        episode.insert("overview_length".to_string(), json!(length));
    }
    for (key, expected) in golden["season_1"].as_object().expect("season_1") {
        if season.get(key).is_some() {
            assert_eq!(&season[key], expected, "{key}");
        }
    }
    let second = call("season", json!({"series_id": 1399, "season_num": 2}));
    assert_eq!(second, golden["season_2_missing"]);
    let args = json!({"series_id": 1399, "season_num": 1, "ep_num": 1});
    assert_eq!(call("episode", args), golden["episode_1_1"]);

    let listing = Tmdb::episodes(&mut FakeHost::new(), &context("tmdb_tv"), "1399", 1);
    let listing = listing.expect("上游正常");
    assert_eq!(listing.len(), 10);
    assert_eq!(listing[0].title.as_deref(), Some("凛冬将至"));
    let cast = golden["episode_1_1"]["cast"].as_array().expect("cast");
    assert_eq!(listing[0].cast.len(), cast.len());
    assert_eq!(json!(listing[0].cast[0].role), cast[0]["character"]);
    assert_eq!(json!(listing[0].cast[0].person_id), cast[0]["person_id"]);
}

fn input(folder: &str, code: &str) -> ResolveInput {
    ResolveInput {
        mode: ResolveMode::Full,
        search_name: folder.to_string(),
        clean_title: None,
        code: code.to_string(),
        candidate_names: vec![folder.to_string(), code.to_string()],
        movie_json: None,
    }
}

/// 真实刮削链在录制上的请求顺序与结果；图片和季请求由宿主侧其他模块发出。
#[test]
fn resolve_ladder() {
    let golden = golden("metadata_orchestration/fixture_ladder.json");
    let mut checked = 0;
    for rung in golden["rungs"].as_array().expect("rungs") {
        let chain = rung["chain"].as_array().expect("chain");
        let mode = match chain.last().and_then(Value::as_str) {
            Some("auto" | "tmdb_movie" | "tmdb_tv") => ResolveMode::Full,
            Some("tmdb_movie_search") => ResolveMode::TitleSearch,
            _ => continue,
        };
        if rung["observed"]["scraper_source"] == "bangumi" {
            continue;
        }
        let folder = rung["folder_levels"].as_str().expect("folder_levels");
        let folder = folder.rsplit('/').next().unwrap_or(folder);
        let mut input = input(folder, rung["code"].as_str().expect("code"));
        input.mode = mode;
        let mut host = FakeHost::new();
        let steps = chain.iter().filter_map(Value::as_str);
        let found = steps.filter(|step| *step != "bangumi").find_map(|step| {
            Tmdb::resolve(
                &mut host,
                &context(step.trim_end_matches("_search")),
                &input,
            )
            .expect("上游正常")
        });
        let source_id = found
            .as_ref()
            .and_then(|found| found.fields.source_id.clone());
        assert_eq!(json!(source_id), rung["observed"]["source_id"], "{rung}");
        let hits = rung["replay"]["hits"].as_array().expect("hits").iter();
        let hits: Vec<&str> = hits
            .filter_map(Value::as_str)
            .filter(|key| key.contains("api.themoviedb.org") && !key.contains("/season/"))
            .collect();
        assert_eq!(host.keys(), hits, "{rung}");
        checked += 1;
    }
    assert_eq!(checked, 6);
}

/// DIFF-060：`auto` 按 ID 命中时字段与详情相同。Python 的这条路径缺 13 个键，
/// 会清空金标 `cleared_on_replace` 列出的六列。
#[test]
fn auto_by_id_fills_every_field() {
    let golden = golden("tmdb/tmdb.auto_path.json");
    let cases = golden["cases"].as_array().expect("cases");
    assert_eq!(cases.len(), 2);
    for (case, (kind, id)) in cases.iter().zip([("movie", "603"), ("tv", "1399")]) {
        assert_eq!(case["case"], format!("{kind}_{id}"));
        let mut host = FakeHost::new();
        let input = input(&format!("片名 [tmdb-{kind}-{id}]"), "");
        let found = Tmdb::resolve(&mut host, &context("auto"), &input).expect("上游正常");
        let found = found.expect("命中");
        assert!(found.exact_match);
        let fields = found.fields;
        let actual = json!({
            "content_rating": fields.content_rating,
            "genre": fields.genre,
            "javdb_thumbnails": fields.javdb_thumbnails,
            "status": fields.status,
            "studios": fields.studios.join(", "),
            "tagline": fields.tagline,
        });
        let cleared = case["cleared_on_replace"].as_array().expect("字段");
        assert_eq!(
            actual.as_object().map(serde_json::Map::len),
            Some(cleared.len())
        );
        for column in cleared {
            let name = column["field"].as_str().expect("列名");
            assert_eq!(actual[name], column["utils_value"], "{kind} {name}");
        }
        let detail = Tmdb::detail(&mut host, &context("auto"), id, Some(kind));
        assert_eq!(detail, Ok(Some(fields)));
    }
}

/// DIFF-058：与 Python 的实际输出相同，上游的关键词只留在 `scraper_raw`，
/// 类型与制片厂取自对应列表。
#[test]
fn keywords_stay_out_of_the_fields() {
    let mut host = FakeHost::new();
    let fields = Tmdb::detail(&mut host, &context("tmdb_movie"), "603", None).expect("上游正常");
    let fields = fields.expect("详情");
    let raw = parse(fields.scraper_raw.as_deref().expect("原始数据")).expect("JSON");
    assert!(raw.truthy("keywords").is_some());
    assert_eq!(fields.keywords, None);
    assert_eq!(fields.genre.as_deref(), Some("动作, 科幻"));
    assert_eq!(fields.studios.len(), 4);
}
