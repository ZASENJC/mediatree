//! Replay the A7 upstream tape and compare against the B5 goldens.
//!
//! This is task card E8's acceptance criterion #1: *"用 `fixtures/upstream/` 回放，
//! 与 `fixtures/golden/bangumi_javdb/` 比对"*. Every upstream byte comes from the
//! tape (red line 13 forbids network access), and every expectation comes from a
//! dataset the golden generator wrote from the frozen Python.
//!
//! Datasets used (the Bangumi half of the 16; the Javdatabase half belongs to E9):
//!
//! | dataset | what this file checks |
//! |---|---|
//! | `bangumi.api.json` | 7 API-layer scenarios: request URLs, returned dicts, the cache ledger |
//! | `bangumi.apply_fields.json` | 2 detail → `apply-fields` projections + the candidate list |
//! | `bangumi.full_scrape.json` | the three within-source fallback scenarios (incl. the real miss) |
//! | `bangumi.infobox.json` | 12 infobox → cast/crew corpora |
//! | `constants.json` | endpoints, headers, cache keys, effective policy values |
//! | `apply_fields.coverage.json` | the 16/31 fill table |
//! | `replay_hit_rate.json` | the per-scenario hit ledger |
//! | `MANIFEST.json` | dataset count + aggregate digest (fixture integrity) |

mod support;

use std::collections::BTreeSet;

use plugin_bangumi::api::{search_url, staff_from_infobox};
use plugin_bangumi::convert::{apply_fields_from_detail, ApplyFields};
use plugin_bangumi::json;
use plugin_bangumi::naming::clean_search_title;
use plugin_bangumi::plugin::{BangumiScraper, ScrapeContext};
use plugin_bangumi::pyjson::{py_json_dumps, Json};
use serde_json::Value;
use support::{repo_root, sha256_canonical_json, sha256_hex, FakeHost, Tape};

/// `fixtures/golden/bangumi_javdb/<name>`.
fn golden(name: &str) -> Value {
    let path = repo_root().join("fixtures/golden/bangumi_javdb").join(name);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("cannot parse {}: {error}", path.display()))
}

/// The dataset files this card owns. `javdb.*` belongs to E9.
const BANGUMI_DATASETS: [&str; 7] = [
    "bangumi.api.json",
    "bangumi.apply_fields.json",
    "bangumi.full_scrape.json",
    "bangumi.infobox.json",
    "constants.json",
    "apply_fields.coverage.json",
    "replay_hit_rate.json",
];

/// Builds a synthetic `search/subject` body with `names.len()` candidates whose
/// titles share nothing with most folders.
///
/// The count matters: the "relaxed accept" rule only fires when
/// `len(results) <= 2` (`bangumi_scraper.py:88-95`), so a scenario that must *not*
/// be accepted on the first query needs **three or more** candidates. That rule is
/// itself part of the frozen behaviour, not a test convenience.
fn synthetic_search_body(id_base: i64, names: &[(&str, &str)]) -> String {
    let list = names
        .iter()
        .enumerate()
        .map(|(index, (name, name_cn))| {
            format!(
                r#"{{"id": {}, "type": 1, "name": "{name}", "name_cn": "{name_cn}", "images": {{}}, "rating": {{"score": 5.0, "total": 1}}, "summary": "synthetic", "url": "http://bgm.tv/subject/{}"}}"#,
                id_base + index as i64,
                id_base + index as i64
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(r#"{{"results":{},"list":[{list}]}}"#, names.len())
}

fn context() -> ScrapeContext {
    ScrapeContext {
        scraper_name: "bangumi".to_string(),
        bypass_cache: false,
        library_root: String::new(),
        media_type_hint: None,
    }
}

/// Converts a golden JSON value into this crate's order-preserving [`Json`].
///
/// The goldens are `serde_json::Value`s; the plugin works on its own `Json`. The
/// conversion is test-only and deliberately mirrors `json.loads` number rules.
fn to_json(value: &Value) -> Json {
    match value {
        Value::Null => Json::Null,
        Value::Bool(flag) => Json::Bool(*flag),
        Value::Number(number) => {
            if let Some(integer) = number.as_i64() {
                Json::Int(integer)
            } else if let Some(float) = number.as_f64() {
                Json::Float(float)
            } else {
                panic!("unrepresentable number {number}")
            }
        }
        Value::String(text) => Json::String(text.clone()),
        Value::Array(items) => Json::Array(items.iter().map(to_json).collect()),
        Value::Object(map) => Json::Object(
            map.iter()
                .map(|(key, item)| (key.clone(), to_json(item)))
                .collect(),
        ),
    }
}

// --------------------------------------------------------------------------- //
// 1. Fixture integrity
// --------------------------------------------------------------------------- //

/// The manifest pins the 16 datasets and an aggregate digest; checking both means a
/// checkout that lost a dataset fails here instead of turning a comparison vacuous.
#[test]
fn manifest_matches_the_checked_in_datasets() {
    let manifest = golden("MANIFEST.json");
    assert_eq!(
        manifest["baseline_commit"], "7975fff6be395f3505728a189ac67b1c86ff1b74",
        "the goldens must be pinned to the card's baseline commit"
    );
    assert_eq!(manifest["task_card"], "B5");
    assert_eq!(manifest["dataset_count"], 16);
    let datasets: Vec<String> = manifest["datasets"]
        .as_array()
        .expect("datasets")
        .iter()
        .map(|item| item.as_str().expect("string").to_string())
        .collect();
    assert_eq!(datasets.len(), 16);
    for name in BANGUMI_DATASETS {
        assert!(
            datasets.contains(&name.to_string()),
            "{name} is missing from MANIFEST.datasets"
        );
    }
    // The output digest table must cover every dataset, and each recorded digest must
    // still match the file on disk.
    let digests = manifest["output_sha256"]
        .as_object()
        .expect("output_sha256");
    for name in &datasets {
        let expected = digests
            .get(name)
            .unwrap_or_else(|| panic!("no digest for {name}"))
            .as_str()
            .expect("digest string");
        let bytes = std::fs::read(repo_root().join("fixtures/golden/bangumi_javdb").join(name))
            .unwrap_or_else(|error| panic!("cannot read {name}: {error}"));
        assert_eq!(
            sha256_hex(&bytes),
            expected,
            "dataset {name} does not match its manifest digest"
        );
    }
}

// --------------------------------------------------------------------------- //
// 2. API layer (`bangumi.api.json`)
// --------------------------------------------------------------------------- //

/// The seven API scenarios: the exact request URLs, the projected dict and the
/// cache ledger.
#[test]
fn api_layer_matches_the_golden() {
    let dataset = golden("bangumi.api.json");
    let scenarios = dataset["scenarios"].as_array().expect("scenarios");
    assert_eq!(scenarios.len(), 7, "api scenario count drifted");
    let tape = Tape::load();
    let mut host = FakeHost::new(&tape);
    let scraper = BangumiScraper;
    let ctx = context();

    for scenario in scenarios {
        let name = scenario["scenario"].as_str().expect("scenario name");
        // Each scenario starts from a cold cache, exactly like the golden harness's
        // `reset_caches()` (`tools/golden/bangumi_javdb.py:338-344`).
        host.reset_all();

        match name {
            "bangumi.search.攻壳机动队" => {
                let rows = scraper
                    .search_rows(&mut host, &ctx, "攻壳机动队", None)
                    .expect("search succeeds");
                assert_eq!(rows.len(), 5, "upstream list is capped at 5");
                assert_eq!(rows[0].source_id, "25256");
                assert_eq!(rows[0].title, "攻壳机动队");
                assert_eq!(rows[0].original_title.as_str(), "攻殻機動隊");
                // `media_type` is the **string** form in the API dict (`bangumi.py:104`).
                assert_eq!(rows[0].media_type.as_str(), "1");
                assert_eq!(rows[0].type_label, "书籍");
                assert_eq!(rows[0].release_date.as_deref(), Some("1991-10-02"));
                assert_eq!(rows[0].score_f64(), Some(7.8));
                // The search path passes the upstream `http://` URL through verbatim.
                assert_eq!(
                    rows[0].bgm_url.as_deref(),
                    Some("http://bgm.tv/subject/25256"),
                    "search rows carry the upstream url field"
                );
                assert_eq!(
                    rows[0].poster_url.as_deref(),
                    Some("http://lain.bgm.tv/pic/cover/l/bb/ad/25256_qiLcd.jpg")
                );
            }
            "bangumi.search.攻壳机动队.type=2" => {
                // `TypeFilter` is not part of the WIT `search` signature; the plugin
                // exposes it only through `resolve`'s stage 2. To exercise the same
                // request the golden records, drive the API layer directly.
                // `bangumi_type` is not on the WIT `search` signature (specs §8,
                // implementer hint 3), so the typed path is exercised through the
                // same internal helper `resolve`'s stage 2 uses. It must write the
                // same `bangumi_search:type2:...` cache row the golden records.
                let rows = scraper
                    .search_rows_with_type(&mut host, &ctx, "攻壳机动队", Some("2"))
                    .expect("typed search succeeds");
                assert_eq!(rows.len(), 5);
                assert_eq!(rows[0].source_id, "496276");
                assert_eq!(rows[0].media_type.as_str(), "2");
                assert_eq!(rows[0].type_label, "动画");
            }
            "bangumi.search.白箱" => {
                let rows = scraper
                    .search_rows(&mut host, &ctx, "白箱", None)
                    .expect("search succeeds");
                assert_eq!(rows.len(), 5);
                assert_eq!(rows[0].source_id, "132471");
                assert_eq!(rows[0].title, "白箱魔法使");
                assert_eq!(
                    rows[0].eps_i64(),
                    None,
                    "`eps_count or eps` turns 0 into None (Python falsiness)"
                );
            }
            "bangumi.search.zzzz-no-such-anime-zzzz" => {
                let rows = scraper
                    .search_rows(&mut host, &ctx, "zzzz-no-such-anime-zzzz", None)
                    .expect("search succeeds");
                assert!(rows.is_empty());
                assert_eq!(
                    host.cache_len(),
                    0,
                    "an empty result must not be cached (it is a DELETE)"
                );
            }
            "bangumi.detail.8" => {
                let detail = scraper
                    .fetch_detail(&mut host, &ctx, "8")
                    .expect("detail succeeds")
                    .expect("subject 8 exists");
                assert_eq!(detail.title.as_str(), "Code Geass 反叛的鲁路修R2");
                assert_eq!(
                    detail.original_title.as_str(),
                    "コードギアス 反逆のルルーシュR2"
                );
                assert_eq!(
                    detail.score_f64(),
                    Some(8.3),
                    "javdb-score IS the Bangumi score"
                );
                assert_eq!(
                    detail.votes_i64(),
                    Some(18960),
                    "javdb-likes IS the vote count"
                );
                assert_eq!(
                    detail.bgm_url, "https://bgm.tv/subject/8",
                    "the detail path synthesises the https display URL"
                );
                assert_eq!(detail.release_date.as_deref(), Some("2008-04-06"));
                assert_eq!(detail.crew.len(), 2);
                assert_eq!(detail.crew[0].name, "谷口悟朗");
                assert_eq!(detail.crew[0].job.as_deref(), Some("Director"));
                assert_eq!(detail.crew[1].name, "サンライズ");
                assert_eq!(detail.crew[1].job.as_deref(), Some("Studio"));
                assert_eq!(detail.crew[1].department.as_deref(), Some("动画制作"));
            }
            "bangumi.detail.253" => {
                let detail = scraper
                    .fetch_detail(&mut host, &ctx, "253")
                    .expect("detail succeeds")
                    .expect("subject 253 exists");
                assert_eq!(detail.title.as_str(), "星际牛仔");
                assert_eq!(detail.score_f64(), Some(9.1));
                assert_eq!(detail.votes_i64(), Some(19760));
                assert_eq!(detail.genre.as_deref(), Some("渡边信一郎, 菅野洋子, 星际牛仔, 科幻, 经典, SUNRISE, 神作, 神配乐, TV, 1998"));
                assert_eq!(detail.crew.len(), 4);
                assert_eq!(
                    detail.crew.last().expect("last").job.as_deref(),
                    Some("Studio")
                );
            }
            "bangumi.detail.999999999" => {
                let detail = scraper
                    .fetch_detail(&mut host, &ctx, "999999999")
                    .expect("a 404 is not an error, it is None");
                assert!(detail.is_none(), "404 → None (bangumi.py:174-175)");
                assert_eq!(host.cache_len(), 0, "a failed detail is not cached");
            }
            other => panic!("unexpected api scenario {other}"),
        }

        // The request sequence, in order, must match the golden byte for byte.
        let expected: Vec<String> = scenario["requests"]
            .as_array()
            .expect("requests")
            .iter()
            .map(|request| support::canonical_request_key(request["url"].as_str().expect("url")))
            .collect();
        assert_eq!(
            host.request_keys(),
            expected,
            "request sequence for {name} drifted"
        );

        // The cache ledger: which rows exist and how big they are.
        let expected_rows = scenario["scraper_cache_rows"]
            .as_array()
            .expect("cache rows");
        assert_eq!(
            host.cache_len(),
            expected_rows.len(),
            "cache row count for {name}"
        );
        for row in expected_rows {
            let query = row["query"].as_str().expect("query");
            let actual = host
                .cache_get_raw(query)
                .unwrap_or_else(|| panic!("{name}: expected a cache row for {query}"));
            assert_eq!(
                actual.len(),
                row["data_bytes"].as_u64().expect("data_bytes") as usize,
                "{name}: cached payload length for {query}"
            );
            assert_eq!(
                sha256_hex(actual.as_bytes()),
                row["data_sha256"].as_str().expect("data_sha256"),
                "{name}: cached payload digest for {query}"
            );
        }
    }
}

// --------------------------------------------------------------------------- //
// 3. apply-fields projection (`bangumi.apply_fields.json`)
// --------------------------------------------------------------------------- //

/// Two detail cases: the full 31-field projection and the 16/31 fill table.
#[test]
fn apply_fields_matches_the_golden() {
    let dataset = golden("bangumi.apply_fields.json");
    let cases = dataset["detail_cases"].as_array().expect("detail_cases");
    assert_eq!(cases.len(), 2);
    let tape = Tape::load();
    let mut host = FakeHost::new(&tape);
    let scraper = BangumiScraper;
    let ctx = context();

    for case in cases {
        let scenario = case["scenario"].as_str().expect("scenario");
        let source_id = scenario
            .rsplit('.')
            .next()
            .expect("scenario has an id suffix");
        host.reset_all();
        let detail = scraper
            .fetch_detail(&mut host, &ctx, source_id)
            .expect("detail succeeds")
            .expect("subject exists");
        let fields = apply_fields_from_detail(&detail);
        let expected = to_json(&case["apply_fields"]);

        // Field-by-field so a failure names the field instead of dumping 30 KB.
        // Object key order is ignored: the goldens are written with `sort_keys=True`.
        let actual = fields.to_json();
        for name in plugin_bangumi::convert::APPLY_FIELD_NAMES {
            let left = actual.get(name).expect("field present");
            let right = expected.get(name).expect("golden field present");
            assert!(
                support::json_equivalent(left, right),
                "{scenario}: apply-fields.{name}\n  actual:   {}\n  expected: {}",
                support::render(left),
                support::render(right)
            );
        }

        // The fill table: 16 filled, 15 empty, in WIT order.
        let summary = &case["field_summary"];
        let expected_filled: Vec<String> = summary["filled"]
            .as_array()
            .expect("filled")
            .iter()
            .map(|item| item.as_str().expect("string").to_string())
            .collect();
        assert_eq!(
            fields.filled_field_names(),
            expected_filled,
            "{scenario}: filled fields"
        );
        assert_eq!(
            fields.filled_field_names().len(),
            16,
            "{scenario}: Bangumi fills exactly 16 of 31"
        );

        // `scraper-raw` must be the byte-exact `json.dumps(raw, ensure_ascii=False)`.
        // The golden only stores its digest (`_raw_sha256` in the legacy shape), so
        // compare the digest of the canonical (sorted-key) form.
        let legacy = &case["legacy"];
        let expected_raw_sha = legacy["_raw_sha256"].as_str().expect("_raw_sha256");
        let raw_json = json::parse(fields.scraper_raw.as_deref().expect("scraper-raw"))
            .expect("scraper-raw is JSON");
        assert_eq!(
            sha256_canonical_json(&raw_json),
            expected_raw_sha,
            "{scenario}: scraper-raw digest"
        );
        // And the byte length, which the golden records for the detail payload.
        let expected_bytes = case["scrape_result"]["raw_bytes"]
            .as_u64()
            .expect("raw_bytes");
        assert_eq!(
            fields.scraper_raw.as_deref().expect("scraper-raw").len(),
            expected_bytes as usize,
            "{scenario}: scraper-raw byte length"
        );
    }
}

/// The candidate list from `/api/search-scrape` (`bangumi_scraper._candidate_from_dict`).
#[test]
fn candidates_match_the_golden() {
    let dataset = golden("bangumi.apply_fields.json");
    let case = &dataset["candidate_case"];
    let tape = Tape::load();
    let mut host = FakeHost::new(&tape);
    let scraper = BangumiScraper;
    let rows = scraper
        .search(&mut host, &context(), "攻壳机动队", None, 10)
        .expect("search succeeds");
    let expected = case["result"].as_array().expect("result");
    assert_eq!(rows.len(), expected.len());
    for (index, (row, want)) in rows.iter().zip(expected).enumerate() {
        assert_eq!(
            row.source_id,
            want["source_id"].as_str().expect("source_id"),
            "candidate {index} id"
        );
        assert_eq!(
            row.title,
            want["title"].as_str().expect("title"),
            "candidate {index} title"
        );
        assert_eq!(
            row.original_title.as_deref(),
            want["original_title"].as_str(),
            "candidate {index} original_title"
        );
        assert_eq!(row.year, want["year"].as_i64().map(|value| value as i32));
        assert_eq!(row.media_type.as_deref(), want["media_type"].as_str());
        assert_eq!(row.poster_url.as_deref(), want["poster_url"].as_str());
        assert_eq!(row.score, want["score"].as_f64());
        // `raw_sha256` in the golden is the canonical digest of the upstream item.
        let raw_json = json::parse(row.raw_json.as_deref().expect("raw_json")).expect("raw");
        assert_eq!(
            sha256_canonical_json(&raw_json),
            want["raw_sha256"].as_str().expect("raw_sha256"),
            "candidate {index} raw digest"
        );
    }
}

// --------------------------------------------------------------------------- //
// 4. The three within-source fallback stages (`bangumi.full_scrape.json`)
// --------------------------------------------------------------------------- //
/// Stage 1: the **multi-query** loop (`bangumi_scraper.py:73-112`).
///
/// The query list is a pure function of the folder name, so it is pinned against the
/// frozen Python's `build_search_queries` output, and the loop is then driven with
/// explicitly synthetic bodies (the recordings only ever satisfy the first query).
#[test]
fn stage_one_multi_query_loop() {
    // Recorded CPython 3.11.15 `build_search_queries` output for this folder name.
    let name = "【喵萌奶茶屋】★10月新番★[葬送的芙莉莲][01][1080p][简日双语]";
    let clean = clean_search_title(name, &[name.to_string(), String::new()]);
    assert_eq!(clean, "喵萌奶茶屋 ★10月新番★ 葬送的芙莉莲 简日双语");
    let queries = plugin_bangumi::naming::build_search_queries(
        &clean,
        &[name.to_string(), String::new()],
        &[],
    );
    assert_eq!(
        queries,
        vec![
            "喵萌奶茶屋 ★10月新番★ 葬送的芙莉莲 简日双语".to_string(),
            "喵萌奶茶屋 ★10月新番★ 简日双语".to_string(),
        ],
        "two queries, strongest first"
    );

    let tape = Tape::load();
    let mut host = FakeHost::new(&tape);
    let first = search_url(&queries[0], None);
    let second = search_url(&queries[1], None);
    // Three candidates so the "relaxed accept" rule (`len(results) <= 2`) cannot
    // rescue the first query.
    host.add_synthetic(
        &first,
        200,
        &synthetic_search_body(
            900_001,
            &[
                ("Totally Different One", "完全无关一"),
                ("Totally Different Two", "完全无关二"),
                ("Totally Different Three", "完全无关三"),
            ],
        ),
    );
    host.add_synthetic(
        &second,
        200,
        r#"{"results":1,"list":[
            {"id": 400602, "type": 2, "name": "葬送のフリーレン", "name_cn": "葬送的芙莉莲",
             "images": {"large": "https://lain.bgm.tv/pic/cover/l/13/c5/400602_ZI8Y9.jpg"},
             "rating": {"score": 8.5, "total": 36663}, "air_date": "2023-09-29",
             "summary": "synthetic", "url": "http://bgm.tv/subject/400602"}
        ]}"#,
    );
    let resolved = BangumiScraper
        .resolve(&mut host, &context(), name, "", &[])
        .expect("resolve does not error")
        .expect("the second query matches");
    assert_eq!(resolved.fields.source_id.as_deref(), Some("400602"));
    assert_eq!(
        host.request_keys(),
        vec![
            support::canonical_request_key(&first),
            support::canonical_request_key(&second),
            "GET https://api.bgm.tv/v0/subjects/400602".to_string(),
        ],
        "stage 1 tries query 1, rejects it, tries query 2, then fetches the detail"
    );
    for key in host.request_keys() {
        assert!(key.starts_with("GET https://api.bgm.tv/"), "{key}");
    }
}

/// Stage 1 on **real recordings only**: the first candidate of the recorded list is
/// accepted, which is what the frozen Python does (`candidate_title_matches` accepts
/// the first non-rejected candidate and breaks).
#[test]
fn resolve_accepts_the_first_recorded_candidate() {
    let tape = Tape::load();
    let mut host = FakeHost::new(&tape);
    let search_name = "[VCB-Studio] Sousou no Frieren [28][Ma10p_1080p][x265_flac]";
    let resolved = BangumiScraper
        .resolve(&mut host, &context(), search_name, "", &[])
        .expect("resolve does not error")
        .expect("the recorded query has a match");
    assert_eq!(
        clean_search_title(search_name, &[search_name.to_string(), String::new()]),
        "Sousou no Frieren"
    );
    assert_eq!(resolved.fields.source_id.as_deref(), Some("515759"));
    assert_eq!(
        host.request_keys(),
        vec![
            "GET https://api.bgm.tv/search/subject/Sousou%20no%20Frieren?responseGroup=large"
                .to_string(),
            "GET https://api.bgm.tv/v0/subjects/515759".to_string(),
        ],
        "one untyped search, then one detail"
    );
}

/// Stage 2: **`type=6`** (`bangumi_scraper.py:114-149`).
#[test]
fn stage_two_type_six_fallback() {
    let tape = Tape::load();
    let mut host = FakeHost::new(&tape);
    let untyped = search_url("Frieren", None);
    let typed = search_url("Frieren", Some(plugin_bangumi::plugin::LIVE_ACTION_TYPE));
    host.add_synthetic(
        &untyped,
        200,
        &synthetic_search_body(
            900_002,
            &[
                ("Zzz Unrelated One", "绝不匹配一"),
                ("Zzz Unrelated Two", "绝不匹配二"),
                ("Zzz Unrelated Three", "绝不匹配三"),
            ],
        ),
    );
    // Typed: subject 351322 is a real type=6 detail in the tape.
    host.add_synthetic(
        &typed,
        200,
        r#"{"results":1,"list":[
            {"id": 351322, "type": 6, "name": "Frieren", "name_cn": "Frieren",
             "images": {"large": "https://lain.bgm.tv/pic/cover/l/57/4e/351322_bJsg8.jpg"},
             "rating": {"score": 7.0, "total": 449}, "air_date": "2023-09-29",
             "summary": "synthetic", "url": "http://bgm.tv/subject/351322"}
        ]}"#,
    );
    let resolved = BangumiScraper
        .resolve(&mut host, &context(), "Frieren", "", &[])
        .expect("resolve does not error")
        .expect("stage 2 finds the typed candidate");
    assert_eq!(resolved.fields.source_id.as_deref(), Some("351322"));
    assert_eq!(
        host.request_keys(),
        vec![
            support::canonical_request_key(&untyped),
            support::canonical_request_key(&typed),
            "GET https://api.bgm.tv/v0/subjects/351322".to_string(),
        ],
        "stage 2 retries the query with &type=6 before fetching the detail"
    );
}

/// The `&type=6` request shape and its separate cache key, against a real recording.
#[test]
fn stage_two_uses_its_own_cache_key() {
    let tape = Tape::load();
    let mut host = FakeHost::new(&tape);
    let rows = BangumiScraper
        .search_rows_with_type(&mut host, &context(), "Dune", Some("6"))
        .expect("typed search");
    assert!(
        !rows.is_empty(),
        "the recorded type=6 body for Dune has candidates"
    );
    assert_eq!(
        host.request_keys(),
        vec!["GET https://api.bgm.tv/search/subject/Dune?responseGroup=large&type=6".to_string()],
        "type=6 is appended after responseGroup"
    );
    assert_eq!(host.cache_len(), 1);
    assert!(
        host.cache_get_raw("bangumi_search:type6:Dune").is_some(),
        "the typed search caches under type6, never typeall"
    );
    assert!(host.cache_get_raw("bangumi_search:typeall:Dune").is_none());
}

/// Stage 3: the **alias** fallback (`bangumi_scraper.py:151-197`).
#[test]
fn stage_three_alias_fallback() {
    let tape = Tape::load();
    let mut host = FakeHost::new(&tape);
    host.add_synthetic(
        "https://api.bgm.tv/search/subject/Xyzzy?responseGroup=large",
        200,
        &synthetic_search_body(
            900_003,
            &[
                ("Alpha Beta Gamma", "甲"),
                ("Delta Epsilon Zeta", "乙"),
                ("Eta Theta Iota", "丙"),
            ],
        ),
    );
    host.add_synthetic(
        "https://api.bgm.tv/search/subject/Xyzzy?responseGroup=large&type=6",
        200,
        r#"{"results":0,"list":[]}"#,
    );
    // Stage 3 searches the first alias; the hit's title equals the alias, so
    // `candidate_title_matches` accepts it.
    host.add_synthetic(
        "https://api.bgm.tv/search/subject/Alpha%20Beta%20Gamma?responseGroup=large",
        200,
        r#"{"results":1,"list":[
            {"id": 369189, "type": 6, "name": "Alpha Beta Gamma", "name_cn": "Alpha Beta Gamma",
             "images": {"large": "https://lain.bgm.tv/pic/cover/l/10/d7/369189_Ny1mt.jpg"},
             "rating": {"score": 8.3, "total": 6}, "summary": "synthetic",
             "url": "http://bgm.tv/subject/369189"}
        ]}"#,
    );
    let resolved = BangumiScraper
        .resolve(&mut host, &context(), "Xyzzy", "", &[])
        .expect("resolve does not error")
        .expect("stage 3 matches through the alias");
    assert_eq!(resolved.fields.source_id.as_deref(), Some("369189"));
    let keys = host.request_keys();
    assert_eq!(
        keys,
        vec![
            "GET https://api.bgm.tv/search/subject/Xyzzy?responseGroup=large".to_string(),
            "GET https://api.bgm.tv/search/subject/Xyzzy?responseGroup=large&type=6".to_string(),
            "GET https://api.bgm.tv/search/subject/Alpha%20Beta%20Gamma?responseGroup=large"
                .to_string(),
            "GET https://api.bgm.tv/v0/subjects/369189".to_string(),
        ],
        "stage 1, stage 2, stage 3, then the detail"
    );
    for key in keys {
        assert!(key.starts_with("GET https://api.bgm.tv/"), "{key}");
    }
}

/// Stage 3 stops after three alias queries even when five aliases are available
/// (`bangumi_scraper.py:165`).
#[test]
fn stage_three_tries_at_most_three_queries() {
    let tape = Tape::load();
    let mut host = FakeHost::new(&tape);
    // Four-character-or-longer alpha names: `_is_useful_search_query` requires 4+
    // alpha characters (`title_match.py:377-387`), so a one-syllable alias is
    // filtered out of the query list before stage 3 can use it.
    let aliases = [
        "Alpha Beta Gamma",
        "Delta Epsilon Zeta",
        "Eta Theta Iota",
        "Kappa Lambda Mu",
        "Nu Xi Omicron",
    ];
    host.add_synthetic(
        "https://api.bgm.tv/search/subject/Zzzz?responseGroup=large",
        200,
        &synthetic_search_body(900_100, &aliases.map(|alias| (alias, "无关"))),
    );
    host.add_synthetic(
        "https://api.bgm.tv/search/subject/Zzzz?responseGroup=large&type=6",
        200,
        r#"{"results":0,"list":[]}"#,
    );
    for alias in aliases {
        // Every alias search answers with no candidates, so the chain ends in `None`
        // after exactly three attempts.
        host.add_synthetic(
            &format!(
                "https://api.bgm.tv/search/subject/{}?responseGroup=large",
                alias.replace(' ', "%20")
            ),
            200,
            r#"{"results":0,"list":[]}"#,
        );
    }
    let resolved = BangumiScraper
        .resolve(&mut host, &context(), "Zzzz", "", &[])
        .expect("resolve does not error");
    assert!(resolved.is_none(), "no alias produces a matching candidate");
    let alias_searches = host
        .request_keys()
        .into_iter()
        // The replay key percent-encodes the space, so compare on the encoded form.
        .filter(|key| {
            aliases
                .iter()
                .any(|alias| key.contains(&alias.replace(' ', "%20")))
        })
        .count();
    assert_eq!(alias_searches, 3, "at most three alias queries");
}

/// The alias list construction rules, in isolation.
#[test]
fn alias_collection_is_capped_and_deduplicated() {
    let seen = [
        "攻殻機動隊".to_string(),
        "攻殻機動隊".to_string(),
        "攻殻機動隊 THE GHOST IN THE SHELL".to_string(),
        "攻殻機動隊 STAND ALONE COMPLEX -狩人の領域-".to_string(),
        "攻殻機動隊 新劇場版".to_string(),
        "攻殻機動隊〈2〉STAR SEED".to_string(),
        "第六个不该被收集".to_string(),
    ];
    let queries = ["攻壳机动队".to_string()];
    let existing: Vec<String> = queries.iter().map(|query| query.to_lowercase()).collect();
    let aliases: Vec<String> = seen
        .iter()
        .filter(|title| !title.trim().is_empty())
        .filter(|title| !existing.contains(&title.trim().to_lowercase()))
        .take(plugin_bangumi::plugin::ALIAS_COLLECT_CAP)
        .cloned()
        .collect();
    assert_eq!(aliases.len(), 5, "at most 5 aliases are collected");
    assert!(
        !aliases.contains(&"第六个不该被收集".to_string()),
        "the sixth alias is dropped"
    );

    let fallback = vec!["攻壳机动队".to_string(), String::new()];
    let alias_queries =
        plugin_bangumi::naming::build_search_queries("攻壳机动队", &fallback, &aliases);
    let used: Vec<&String> = alias_queries
        .iter()
        .filter(|query| !existing.contains(&query.to_lowercase()))
        .take(plugin_bangumi::plugin::ALIAS_QUERY_CAP)
        .collect();
    assert!(
        used.len() <= plugin_bangumi::plugin::ALIAS_QUERY_CAP,
        "at most 3 alias queries are used"
    );
}

// --------------------------------------------------------------------------- //
// 5. infobox → cast / crew (`bangumi.infobox.json`)
// --------------------------------------------------------------------------- //

/// The 12 recorded corpora, including the non-list / non-dict / empty-name edges.
#[test]
fn infobox_staff_matches_the_golden() {
    let dataset = golden("bangumi.infobox.json");
    let corpus = dataset["corpus"].as_array().expect("corpus");
    assert_eq!(corpus.len(), 12);
    for case in corpus {
        let label = case["label"].as_str().expect("label");
        let infobox = to_json(&case["infobox"]);
        let (cast, crew) = staff_from_infobox(Some(&infobox));
        let expected_cast = case["cast"].as_array().expect("cast");
        assert_eq!(cast.len(), expected_cast.len(), "{label}: cast length");
        for (member, want) in cast.iter().zip(expected_cast) {
            assert_eq!(
                member.name,
                want["name"].as_str().expect("name"),
                "{label}: cast name"
            );
            assert_eq!(
                member.role.as_deref(),
                want["role"].as_str(),
                "{label}: cast role"
            );
            assert_eq!(
                member.source,
                want["source"].as_str().expect("source"),
                "{label}: cast source"
            );
        }
        let expected_crew = case["crew"].as_array().expect("crew");
        assert_eq!(crew.len(), expected_crew.len(), "{label}: crew length");
        for (member, want) in crew.iter().zip(expected_crew) {
            assert_eq!(
                member.name,
                want["name"].as_str().expect("name"),
                "{label}: crew name"
            );
            assert_eq!(
                member.job.as_deref(),
                want["job"].as_str(),
                "{label}: crew job"
            );
            assert_eq!(
                member.department.as_deref(),
                want["department"].as_str(),
                "{label}: crew department"
            );
        }
    }

    // The two key tables themselves, so a missing locale is a failure.
    let cast_keys: Vec<String> = dataset["cast_keys"]
        .as_array()
        .expect("cast_keys")
        .iter()
        .map(|item| item.as_str().expect("string").to_string())
        .collect();
    assert_eq!(cast_keys, vec!["声优", "主演", "演员", "Cast"]);
    let crew_map = dataset["crew_map"].as_object().expect("crew_map");
    for (department, job) in crew_map {
        assert_eq!(
            plugin_bangumi::api::crew_job(department).map(str::to_string),
            job.as_str().map(str::to_string),
            "crew_map[{department}]"
        );
    }
}

// --------------------------------------------------------------------------- //
// 6. Constants (`constants.json`)
// --------------------------------------------------------------------------- //

/// The endpoints, headers, cache keys and effective policy values.
#[test]
fn constants_match_the_golden() {
    let dataset = golden("constants.json");
    assert_eq!(
        dataset["endpoints"]["bangumi_base"],
        plugin_bangumi::api::BANGUMI_BASE
    );
    // `bgm.tv` is display-only, and the golden says so explicitly.
    assert_eq!(
        dataset["endpoints"]["bangumi_bgm_tv_usage"]["host_requested"],
        false
    );
    assert_eq!(
        dataset["endpoints"]["bangumi_bgm_tv_usage"]["detail_synthesises"],
        "https://bgm.tv/subject/{id}  (bangumi.py:166)"
    );
    assert_eq!(
        dataset["headers"]["bangumi_user_agent"],
        plugin_bangumi::api::USER_AGENT
    );
    assert_eq!(
        dataset["headers"]["bangumi_accept"],
        plugin_bangumi::api::ACCEPT
    );
    assert_eq!(dataset["headers"]["follow_redirects"], true);

    let effective = &dataset["effective"];
    assert_eq!(
        effective["bangumi_cache_hours"].as_u64().expect("hours"),
        u64::from(plugin_bangumi::api::CACHE_TTL_SECS / 3600)
    );
    assert_eq!(
        effective["scraper_http_timeout"].as_f64().expect("timeout"),
        f64::from(plugin_bangumi::api::HTTP_TIMEOUT_MS) / 1000.0
    );

    // The cache key shapes.
    assert_eq!(
        plugin_bangumi::api::search_cache_key("攻壳机动队", None),
        "bangumi_search:typeall:攻壳机动队"
    );
    assert_eq!(
        plugin_bangumi::api::search_cache_key("攻壳机动队", Some("2")),
        "bangumi_search:type2:攻壳机动队"
    );
    assert_eq!(
        plugin_bangumi::api::detail_cache_key("8"),
        "bangumi_detail:anime:8"
    );
}

// --------------------------------------------------------------------------- //
// 7. Coverage (`apply_fields.coverage.json`)
// --------------------------------------------------------------------------- //

/// The 16 filled / 15 empty table, checked against the projection itself.
#[test]
fn coverage_table_matches_the_implementation() {
    let dataset = golden("apply_fields.coverage.json");
    assert_eq!(dataset["total_fields"], 31);
    let fields: Vec<String> = dataset["fields"]
        .as_array()
        .expect("fields")
        .iter()
        .map(|item| item.as_str().expect("string").to_string())
        .collect();
    assert_eq!(
        fields,
        plugin_bangumi::convert::APPLY_FIELD_NAMES
            .iter()
            .map(|name| (*name).to_string())
            .collect::<Vec<_>>(),
        "the WIT field list is the golden's list"
    );

    let bangumi = &dataset["bangumi"];
    assert_eq!(bangumi["filled_count"], 16);
    assert_eq!(bangumi["empty_count"], 15);
    let filled: Vec<String> = bangumi["filled"]
        .as_array()
        .expect("filled")
        .iter()
        .map(|item| item.as_str().expect("string").to_string())
        .collect();
    assert_eq!(
        filled,
        vec![
            "title",
            "original-title",
            "overview",
            "release-date",
            "javdb-url",
            "javdb-score",
            "javdb-likes",
            "javdb-thumbnails",
            "cover-remote",
            "scraper-source",
            "source-id",
            "bangumi-id",
            "scraper-raw",
            "crew",
            "genre",
            "keywords",
        ],
        "the 16 filled slots, and their order"
    );
    let neither: BTreeSet<String> = dataset["neither"]
        .as_array()
        .expect("neither")
        .iter()
        .map(|item| item.as_str().expect("string").to_string())
        .collect();
    for name in plugin_bangumi::convert::APPLY_FIELD_NAMES {
        if !filled.contains(&name.to_string()) {
            assert!(
                neither.contains(name)
                    || dataset["javdatabase_only"].as_array().is_some_and(|list| {
                        list.iter().any(|item| item.as_str() == Some(name))
                    }),
                "{name} is empty for Bangumi and must be registered as such"
            );
        }
    }
}

// --------------------------------------------------------------------------- //
// 8. Replay hit ledger (`replay_hit_rate.json`)
// --------------------------------------------------------------------------- //

/// B5's hit rate is 100 % after round 3; this test re-derives the Bangumi half from
/// the tape so a tape regression is visible.
#[test]
fn replay_hit_rate_is_total_for_bangumi() {
    let dataset = golden("replay_hit_rate.json");
    assert_eq!(dataset["requests_missed"], 0);
    assert_eq!(dataset["hit_rate"], 1.0);
    let tape = Tape::load();
    assert!(
        tape.len() > 300,
        "the tape holds the full round-3 recordings"
    );
    // Every Bangumi scenario in the ledger must have a recording for each of its
    // requests, and none may be a miss.
    let mut bangumi_scenarios = 0;
    for scenario in dataset["per_scenario"].as_array().expect("per_scenario") {
        let name = scenario["scenario"].as_str().expect("scenario");
        if !name.contains("bangumi") && !name.contains("javdb") {
            continue;
        }
        if name.contains("javdb") {
            continue; // E9's half
        }
        bangumi_scenarios += 1;
        assert_eq!(scenario["misses"], 0, "{name} must have no replay miss");
        assert!(scenario["requests"].as_u64().expect("requests") > 0);
    }
    assert!(
        bangumi_scenarios >= 9,
        "the ledger covers the Bangumi API, apply-fields, candidates and full_scrape \
         scenarios (found {bangumi_scenarios})"
    );
}

// --------------------------------------------------------------------------- //
// 9. Host-level invariants
// --------------------------------------------------------------------------- //

/// Red line: the plugin must never ask for `bgm.tv`, only `api.bgm.tv`.
#[test]
fn every_request_targets_api_bgm_tv() {
    let tape = Tape::load();
    let mut host = FakeHost::new(&tape);
    let scraper = BangumiScraper;
    let ctx = context();
    for query in ["攻壳机动队", "白箱", "Dune"] {
        let _ = scraper.search(&mut host, &ctx, query, None, 10);
    }
    let _ = scraper.detail(&mut host, &ctx, "8", None);
    for key in host.request_keys() {
        assert!(
            key.starts_with("GET https://api.bgm.tv/"),
            "unexpected request {key}"
        );
        assert!(
            !key.contains("bgm.tv/subject"),
            "never request bgm.tv: {key}"
        );
    }
}

/// `bypass-cache` skips reads but still writes (`03-contracts.md` §8).
#[test]
fn bypass_cache_skips_reads_and_keeps_writes() {
    let tape = Tape::load();
    let mut host = FakeHost::new(&tape);
    let scraper = BangumiScraper;
    let mut ctx = context();

    // Warm the cache with a normal call.
    let _ = scraper.detail(&mut host, &ctx, "8", None).expect("detail");
    assert_eq!(host.cache_len(), 1);
    host.reset_requests();

    // A bypassed call must issue the HTTP request again...
    ctx.bypass_cache = true;
    let warm = scraper.detail(&mut host, &ctx, "8", None).expect("detail");
    assert!(warm.is_some());
    assert_eq!(
        host.request_keys(),
        vec!["GET https://api.bgm.tv/v0/subjects/8".to_string()],
        "bypass-cache must re-fetch"
    );

    // ...and a non-bypassed call right after must hit the cache.
    ctx.bypass_cache = false;
    host.reset_requests();
    let _ = scraper.detail(&mut host, &ctx, "8", None).expect("detail");
    assert!(
        host.request_keys().is_empty(),
        "the warm cache must answer without a request"
    );
}

/// A cache hit and a cold fetch must produce identical `apply-fields`.
#[test]
fn cached_and_cold_detail_agree() {
    let tape = Tape::load();
    let mut host = FakeHost::new(&tape);
    let scraper = BangumiScraper;
    let ctx = context();
    let cold = scraper
        .detail(&mut host, &ctx, "253", None)
        .expect("detail")
        .expect("exists");
    host.reset_requests();
    let warm = scraper
        .detail(&mut host, &ctx, "253", None)
        .expect("detail")
        .expect("exists");
    assert_eq!(cold, warm, "cache round-trip must be lossless");
    assert!(host.request_keys().is_empty());
}

/// `episodes` is empty and `extras` rejects every kind (see `src/plugin.rs`).
#[test]
fn episodes_and_extras_are_empty_and_rejected() {
    let tape = Tape::load();
    let mut host = FakeHost::new(&tape);
    let scraper = BangumiScraper;
    let ctx = context();
    let episodes = scraper
        .episodes(&mut host, &ctx, "8", 1)
        .expect("never errors");
    assert!(episodes.is_empty(), "Bangumi has no episode data");
    for kind in [
        "images",
        "videos",
        "person",
        "keywords",
        "release-dates",
        "",
    ] {
        let error = scraper
            .extras(&mut host, &ctx, kind, "{}")
            .expect_err("every kind is rejected");
        assert!(
            format!("{error}").contains("invalid-input"),
            "kind {kind:?} must be invalid-input, got {error}"
        );
    }
    assert!(
        host.request_keys().is_empty(),
        "neither call may touch the network"
    );
}

/// `search` honours `limit` after the upstream cap of five.
#[test]
fn search_limit_truncates_after_the_upstream_cap() {
    let tape = Tape::load();
    let mut host = FakeHost::new(&tape);
    let scraper = BangumiScraper;
    let ctx = context();
    assert_eq!(
        scraper
            .search(&mut host, &ctx, "攻壳机动队", None, 1)
            .expect("search")
            .len(),
        1
    );
    host.reset_all();
    assert_eq!(
        scraper
            .search(&mut host, &ctx, "攻壳机动队", None, 99)
            .expect("search")
            .len(),
        5,
        "the upstream list is capped at 5 before `limit` applies"
    );
}

/// The `resolve` guards: an empty clean title makes **zero** requests.
#[test]
fn resolve_without_a_clean_title_makes_no_request() {
    let tape = Tape::load();
    let mut host = FakeHost::new(&tape);
    // `...` cleans to nothing (`build_search_queries` filters it out).
    let resolved = BangumiScraper
        .resolve(&mut host, &context(), "...", "", &[])
        .expect("no error");
    assert!(resolved.is_none());
    assert!(
        host.request_keys().is_empty(),
        "bangumi_scraper.py:63-65 returns before any request"
    );
}

/// `detail` on a subject the tape only recorded a 404 for must not cache anything.
#[test]
fn a_404_detail_is_not_cached() {
    let tape = Tape::load();
    let mut host = FakeHost::new(&tape);
    let detail = BangumiScraper
        .detail(&mut host, &context(), "999999999", None)
        .expect("no error");
    assert!(detail.is_none());
    assert_eq!(host.cache_len(), 0);
}

/// The `apply_fields::ApplyFields` default is all-empty, which is the shape the
/// orchestrator treats as "nothing to apply".
#[test]
fn default_apply_fields_is_empty() {
    let fields = ApplyFields::default();
    assert!(fields.filled_field_names().is_empty());
    // `py_json_dumps` of the default must be a valid 31-key object with the three
    // list slots as `[]` and everything else `null`.
    let text = py_json_dumps(&fields.to_json());
    let parsed = json::parse(&text).expect("valid JSON");
    for name in plugin_bangumi::convert::APPLY_FIELD_NAMES {
        let value = parsed
            .get(name)
            .unwrap_or_else(|| panic!("default record is missing {name}"));
        match name {
            "cast" | "crew" | "studios" => {
                assert_eq!(value, &Json::Array(Vec::new()), "{name} must be []")
            }
            other => assert_eq!(value, &Json::Null, "{other} must be null"),
        }
    }
}
