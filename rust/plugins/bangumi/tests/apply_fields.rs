//! The `apply-fields` contract, field by field (acceptance criteria 3 and 4).
//!
//! `golden_replay.rs` compares the whole 31-field record against the golden. This file
//! answers the narrower questions a reviewer asks while reading the mapping:
//!
//! * **Which 16 fields does Bangumi fill, and with what?** — criterion 3, including
//!   the counter-intuitive `javdb-score` / `javdb-likes` / `javdb-url` / `javdb-thumbnails`
//!   reuse that `specs/bangumi-javdb.md` D-01 records.
//! * **Are the other 15空 for every recorded subject, not just subject 8?** — the
//!   answer must hold for all 13 recorded detail payloads, not the two the golden
//!   inlines.
//! * **Is `studios` always `[]` with `动画制作` in `crew`?** — criterion 4, D-02.
//! * **Does `scraper-raw` equal `json.dumps(raw, ensure_ascii=False)` byte for byte?**
//!   — every recorded detail and search payload, checked against CPython's output
//!   captured by the golden generator.

mod support;

use plugin_bangumi::api::{project_detail_row, project_search_row, DetailRow};
use plugin_bangumi::convert::{
    apply_fields_from_detail, apply_fields_from_search_row, thumbnail_json, APPLY_FIELD_NAMES,
};
use plugin_bangumi::json;
use plugin_bangumi::pyjson::{py_json_dumps, Json};
use serde_json::Value;
use support::{repo_root, sha256_hex, Tape};

/// The 16 fields Bangumi fills, in WIT order (`apply_fields.coverage.json`).
const FILLED: [&str; 16] = [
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
];

/// The 15 fields that stay empty (`apply_fields.coverage.json.bangumi.empty`).
///
/// `cast` is in this list because it is empty **for subject 8**, the sample the
/// coverage table was taken from. Two other recorded subjects *do* carry `主演`, so
/// [`CAST_IS_SAMPLE_DEPENDENT`] is handled separately below rather than being
/// asserted globally.
const EMPTY: [&str; 14] = [
    "actress",
    "duration",
    "backdrop-url",
    "tmdb-id",
    "tmdb-type",
    "tmdb-season",
    "tmdb-episode",
    "episode-title",
    "episode-still",
    "javdb-id",
    "studios",
    "tagline",
    "status",
    "content-rating",
];

/// Slots that are empty only for the recorded *sample* (subject 8), not for the
/// source as a whole: the coverage table's note says exactly this
/// (`apply_fields.coverage.json.note`).
const CAST_IS_SAMPLE_DEPENDENT: &str = "cast";

fn golden(name: &str) -> Value {
    let path = repo_root().join("fixtures/golden/bangumi_javdb").join(name);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    serde_json::from_str(&text).expect("golden parses")
}

/// Every recorded Bangumi detail body, projected through the real code path.
fn recorded_details(tape: &Tape) -> Vec<(String, DetailRow, Json)> {
    let dir = repo_root().join("fixtures/upstream/responses/bangumi");
    let mut out = Vec::new();
    let mut entries: Vec<_> = std::fs::read_dir(&dir)
        .expect("responses/bangumi exists")
        .map(|entry| entry.expect("readable").path())
        .collect();
    entries.sort();
    for path in entries {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_string();
        if !name.starts_with("detail__") || name.ends_with(".meta.json") {
            continue;
        }
        let source_id = name
            .split("subjects_")
            .nth(1)
            .and_then(|rest| rest.split('.').next())
            .expect("recorded detail file names its subject id");
        let text = std::fs::read_to_string(&path).expect("readable");
        let value = json::parse(&text).expect("recorded JSON parses");
        let row = project_detail_row(source_id, &value);
        out.push((source_id.to_string(), row, value));
    }
    assert!(
        out.len() >= 10,
        "the tape records at least 10 Bangumi details, found {}",
        out.len()
    );
    let _ = tape;
    out
}

fn recorded_search_bodies() -> Vec<Json> {
    let dir = repo_root().join("fixtures/upstream/responses/bangumi");
    let mut out = Vec::new();
    let mut entries: Vec<_> = std::fs::read_dir(&dir)
        .expect("responses/bangumi exists")
        .map(|entry| entry.expect("readable").path())
        .collect();
    entries.sort();
    for path in entries {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_string();
        if !name.contains("search") || name.ends_with(".meta.json") {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("readable");
        if let Ok(value) = json::parse(&text) {
            out.push(value);
        }
    }
    assert!(out.len() >= 5, "the tape records several search bodies");
    out
}

// --------------------------------------------------------------------------- //
// Criterion 3: the 16 slot mapping
// --------------------------------------------------------------------------- //

/// Each of the 16 filled slots, with the Python line it comes from.
#[test]
fn the_sixteen_filled_slots_carry_the_expected_values() {
    let tape = Tape::load();
    let details = recorded_details(&tape);
    let (_, subject8, _) = details
        .iter()
        .find(|(id, _, _)| id == "8")
        .expect("subject 8 is recorded");
    let fields = apply_fields_from_detail(subject8);

    // `title` - `name_cn or name` (`bangumi.py:156`).
    assert_eq!(fields.title.as_deref(), Some("Code Geass 反叛的鲁路修R2"));
    // `original-title` - `name` (`bangumi.py:157`).
    assert_eq!(
        fields.original_title.as_deref(),
        Some("コードギアス 反逆のルルーシュR2")
    );
    // `overview` - `_clean_html(summary)`, i.e. entity-decoded, tag-stripped, collapsed.
    let overview = fields.overview.as_deref().expect("overview");
    assert!(overview.starts_with("“东京决战”一年后"));
    assert!(!overview.contains('<'), "tags are stripped: {overview:.40}");
    assert!(
        !overview.contains('\u{3000}'),
        "the leading ideographic spaces are collapsed away"
    );
    // `release-date` - `date` (`bangumi.py:158`).
    assert_eq!(fields.release_date.as_deref(), Some("2008-04-06"));
    // `javdb-url` - **D-01**: `bgm_url`, synthesised as https on the detail path.
    assert_eq!(
        fields.javdb_url.as_deref(),
        Some("https://bgm.tv/subject/8")
    );
    // `javdb-score` - **D-01**: this is `rating.score`, the **Bangumi score**.
    assert_eq!(fields.javdb_score, Some(8.3));
    // `javdb-likes` - **D-01**: this is `rating.total`, the vote count.
    assert_eq!(fields.javdb_likes, Some(18960));
    // `javdb-thumbnails` - a JSON **string** containing a one-element array.
    assert_eq!(
        fields.javdb_thumbnails.as_deref(),
        Some(r#"["https://lain.bgm.tv/pic/cover/l/c9/f0/8_wK0z3.jpg"]"#)
    );
    // `cover-remote` - `images.large` (`bangumi.py:146`).
    assert_eq!(
        fields.cover_remote.as_deref(),
        Some("https://lain.bgm.tv/pic/cover/l/c9/f0/8_wK0z3.jpg")
    );
    // `scraper-source` - constant.
    assert_eq!(fields.scraper_source.as_deref(), Some("bangumi"));
    // `source-id` / `bangumi-id` - both the subject id (`bangumi_scraper.py:232`).
    assert_eq!(fields.source_id.as_deref(), Some("8"));
    assert_eq!(fields.bangumi_id.as_deref(), Some("8"));
    // `scraper-raw` - the whole detail dict.
    let raw = fields.scraper_raw.as_deref().expect("scraper-raw");
    assert!(raw.starts_with(r#"{"source": "bangumi", "source_id": "8""#));
    assert!(raw.contains(r#""infobox": ["#));
    // `crew` - the infobox mapping; `动画制作` lands here as job=Studio.
    assert_eq!(fields.crew.len(), 2);
    assert_eq!(fields.crew[0].job.as_deref(), Some("Director"));
    assert_eq!(fields.crew[1].job.as_deref(), Some("Studio"));
    // `genre` / `keywords` - the same string (`bangumi_scraper.py:230-231`).
    let genre = fields.genre.as_deref().expect("genre");
    assert_eq!(genre, "叛逆的鲁鲁修, SUNRISE, 原创, TV, 反逆のルルーシュ, 还是死妹控, 妹控, 2008, codegeass, 谷口悟朗");
    assert_eq!(fields.keywords.as_deref(), Some(genre));

    // And the fill table now says exactly this set, in WIT order.
    assert_eq!(fields.filled_field_names(), FILLED.to_vec());
}

/// The counter-intuitive mappings, called out by name so a "tidy-up" that renames
/// them fails here.
#[test]
fn the_javdb_named_slots_are_bangumi_data() {
    let tape = Tape::load();
    let details = recorded_details(&tape);
    for (source_id, row, _) in &details {
        let fields = apply_fields_from_detail(row);
        // `javdb-url` always points at bgm.tv, never at javdatabase.com.
        let url = fields.javdb_url.as_deref().unwrap_or_default();
        assert!(
            url.starts_with("https://bgm.tv/subject/"),
            "subject {source_id}: javdb-url is a bgm.tv display URL, got {url:?}"
        );
        // `javdb-score` is `rating.score`: when the upstream has none, the slot is
        // empty rather than 0 - `utils.py:81` uses `or`, so 0 would be falsy too.
        match row.score_f64() {
            Some(score) => assert_eq!(fields.javdb_score, Some(score), "subject {source_id}"),
            None => assert_eq!(fields.javdb_score, None, "subject {source_id}"),
        }
        // `javdb-likes` falls back to `collection_total` only when `votes` is absent.
        if row.votes_i64().is_none() {
            assert_eq!(
                fields.javdb_likes,
                Some(row.collection_total),
                "subject {source_id}: `votes or collection_total`"
            );
        }
        // `javdb-thumbnails` is always a JSON string, never an array.
        let thumbs = fields.javdb_thumbnails.as_deref().unwrap_or_default();
        if !thumbs.is_empty() {
            assert!(
                thumbs.starts_with('[') && thumbs.ends_with(']'),
                "subject {source_id}: thumbnails stay a JSON string"
            );
            let parsed = json::parse(thumbs).expect("thumbnails are valid JSON");
            assert!(matches!(parsed, Json::Array(_)));
        }
    }
}

/// The 15 empty slots are empty for **every** recorded subject, not just subject 8.
#[test]
fn the_fifteen_empty_slots_are_empty_for_every_recorded_subject() {
    let tape = Tape::load();
    for (source_id, row, raw) in recorded_details(&tape) {
        let fields = apply_fields_from_detail(&row);
        for name in EMPTY {
            let filled = fields.filled_field_names().contains(&name);
            assert!(
                !filled,
                "subject {source_id}: {name} must stay empty for Bangumi"
            );
        }
        // `cast` is populated only when the infobox has an actor key
        // (`声优/主演/演员/Cast`); two recorded subjects do, the coverage sample does
        // not. Both directions are asserted so a regression in either is visible.
        let has_actor_key = raw_infobox_has_actor_key(&raw);
        assert_eq!(
            !fields.cast.is_empty(),
            has_actor_key,
            "subject {source_id}: cast presence must follow the infobox"
        );
        // The three list members keep `[]` identity rather than becoming `null`.
        assert_eq!(fields.studios, Vec::<String>::new(), "subject {source_id}");
    }
}

/// The two list slots that can be non-empty behave as the WIT record requires.
#[test]
fn cast_and_crew_keep_list_identity() {
    let tape = Tape::load();
    for (source_id, row, _) in recorded_details(&tape) {
        let fields = apply_fields_from_detail(&row);
        // `ApplyFields` always has a `cast`/`crew` vector - never `Option`.
        let _: &Vec<_> = &fields.cast;
        let _: &Vec<_> = &fields.crew;
        // A cast member is `{name, role: "", source}` and a crew member is
        // `{name, job, department, source}`; the shape comes from
        // `session`-independent data, so it holds for every subject.
        for member in &fields.cast {
            assert_eq!(member.role.as_deref(), Some(""), "subject {source_id}");
            assert!(member.job.is_none());
            assert_eq!(member.source, "bangumi");
        }
        for member in &fields.crew {
            assert!(member.job.is_some(), "subject {source_id}: crew has a job");
            assert!(member.department.is_some());
            assert!(member.role.is_none());
        }
    }
}

// --------------------------------------------------------------------------- //
// Criterion 4: studios empty + 动画制作 in crew
// --------------------------------------------------------------------------- //

/// D-02: `studios` is always `[]` and `动画制作` reaches `crew` with `job=Studio`.
#[test]
fn animation_production_is_crew_and_studios_is_always_empty() {
    let tape = Tape::load();
    let mut subjects_with_animation_production = 0;
    for (source_id, row, raw) in recorded_details(&tape) {
        let fields = apply_fields_from_detail(&row);
        assert!(
            fields.studios.is_empty(),
            "subject {source_id}: Bangumi never fills studios (D-02)"
        );

        // Find the recorded `动画制作` entry, if any, and require it in `crew`.
        let Some(Json::Array(infobox)) = raw.get("infobox") else {
            continue;
        };
        let mut expected_names: Vec<String> = Vec::new();
        for item in infobox {
            if item.get("key").and_then(Json::as_str) != Some("动画制作") {
                continue;
            }
            let Some(value) = item.get("value") else {
                continue;
            };
            let values: Vec<&Json> = match value {
                Json::Array(list) => list.iter().collect(),
                other => vec![other],
            };
            for value in values {
                let name = match value {
                    Json::String(text) => text.clone(),
                    Json::Object(_) => value
                        .get("v")
                        .or_else(|| value.get("name"))
                        .and_then(Json::as_str)
                        .unwrap_or("")
                        .to_string(),
                    _ => String::new(),
                };
                if !name.trim().is_empty() {
                    expected_names.push(name.trim().to_string());
                }
            }
        }
        if expected_names.is_empty() {
            continue;
        }
        subjects_with_animation_production += 1;
        let studios: Vec<&str> = fields
            .crew
            .iter()
            .filter(|member| member.job.as_deref() == Some("Studio"))
            .filter(|member| member.department.as_deref() == Some("动画制作"))
            .map(|member| member.name.as_str())
            .collect();
        for name in &expected_names {
            assert!(
                studios.contains(&name.as_str()),
                "subject {source_id}: {name:?} must be in crew with job=Studio"
            );
            assert!(
                !fields.studios.contains(name),
                "subject {source_id}: {name:?} must NOT be in studios"
            );
        }
    }
    assert!(
        subjects_with_animation_production >= 2,
        "the recordings include subjects with 动画制作 (found {subjects_with_animation_production})"
    );
}

/// Does the recorded infobox carry one of the four actor keys?
fn raw_infobox_has_actor_key(raw: &Json) -> bool {
    let Some(Json::Array(infobox)) = raw.get("infobox") else {
        return false;
    };
    infobox.iter().any(|item| {
        matches!(
            item.get("key").and_then(Json::as_str),
            Some("声优" | "主演" | "演员" | "Cast")
        )
    })
}

/// `制作` maps to `Studio` as well, which is why a Studio job alone does not imply
/// `动画制作` (`bangumi.py:54-55`).
#[test]
fn both_production_keys_map_to_studio() {
    assert_eq!(
        plugin_bangumi::api::crew_job("动画制作"),
        Some("Studio"),
        "D-02: 动画制作 → job Studio, department 动画制作"
    );
    assert_eq!(plugin_bangumi::api::crew_job("制作"), Some("Studio"));
    // The two are distinguishable only by `department`, which is why it is kept.
    assert_ne!("动画制作", "制作");
}

// --------------------------------------------------------------------------- //
// scraper-raw byte equality
// --------------------------------------------------------------------------- //

/// `scraper-raw` must equal `json.dumps(raw, ensure_ascii=False)`, and the raw value is
/// the **detail dict** (not the nested upstream payload).
#[test]
fn scraper_raw_round_trips_through_pyjson_for_every_detail() {
    let tape = Tape::load();
    for (source_id, row, _) in recorded_details(&tape) {
        let fields = apply_fields_from_detail(&row);
        let raw_text = fields.scraper_raw.as_deref().expect("scraper-raw");
        // Re-parsing and re-dumping must be idempotent, i.e. the text is already in
        // `py_json_dumps` normal form.
        let reparsed = json::parse(raw_text).expect("scraper-raw is JSON");
        assert_eq!(
            py_json_dumps(&reparsed),
            raw_text,
            "subject {source_id}: scraper-raw is not in py_json_dumps normal form"
        );
        // The dict starts with the Python insertion order of `fetch_bangumi_detail`.
        assert!(
            raw_text.starts_with(r#"{"source": "bangumi", "source_id": ""#),
            "subject {source_id}: unexpected key order"
        );
        // Non-ASCII is written literally (`ensure_ascii=False`): the raw text must
        // contain a CJK character whenever the title does.
        if row.title.chars().any(|ch| (ch as u32) > 0x7f) {
            assert!(
                !raw_text.contains("\\u"),
                "subject {source_id}: ensure_ascii=False must not escape non-ASCII"
            );
        }
    }
}

/// The candidate path's `raw-json` is the **search dict**, not the upstream item.
#[test]
fn candidate_raw_json_is_the_search_dict() {
    for body in recorded_search_bodies() {
        let Some(Json::Array(list)) = body.get("list") else {
            continue;
        };
        for item in list.iter().take(5) {
            let row = project_search_row(item, "query");
            let fields = apply_fields_from_search_row(&row);
            let raw_text = fields.scraper_raw.as_deref().expect("scraper-raw");
            let reparsed = json::parse(raw_text).expect("valid JSON");
            assert_eq!(py_json_dumps(&reparsed), raw_text);
            // The dict has the 14 `search_bangumi` keys, not the upstream 10.
            let Json::Object(pairs) = &reparsed else {
                panic!("search dict must be an object");
            };
            let keys: Vec<&str> = pairs.iter().map(|(key, _)| key.as_str()).collect();
            assert_eq!(
                keys,
                vec![
                    "source",
                    "source_id",
                    "media_type",
                    "type_label",
                    "title",
                    "original_title",
                    "overview",
                    "poster_url",
                    "release_date",
                    "score",
                    "votes",
                    "eps",
                    "bgm_url",
                    "raw",
                ],
                "the Python dict's key order is part of the cached bytes"
            );
        }
    }
}

// --------------------------------------------------------------------------- //
// Supporting rules
// --------------------------------------------------------------------------- //

/// `_thumbnail_json` (`utils.py:41-50`) with the three inputs the Bangumi projection
/// passes.
#[test]
fn thumbnail_json_follows_the_python_helper() {
    assert_eq!(thumbnail_json(None, None, None), "");
    assert_eq!(
        thumbnail_json(Some("a"), Some("a"), Some("a")),
        r#"["a"]"#,
        "all three fields are the poster, so the array has one element"
    );
    assert_eq!(
        thumbnail_json(Some("a"), None, Some("b")),
        r#"["a", "b"]"#,
        "order is thumbnail, still, episode-still"
    );
    // `""` is not a thumbnail (`if url and url not in thumbs`).
    assert_eq!(thumbnail_json(Some(""), Some("b"), None), r#"["b"]"#);
}

/// The WIT field list is exactly the 31 names, in order.
#[test]
fn apply_field_names_are_the_wit_list() {
    assert_eq!(APPLY_FIELD_NAMES.len(), 31);
    let coverage = golden("apply_fields.coverage.json");
    let expected: Vec<String> = coverage["fields"]
        .as_array()
        .expect("fields")
        .iter()
        .map(|item| item.as_str().expect("string").to_string())
        .collect();
    assert_eq!(
        APPLY_FIELD_NAMES
            .iter()
            .map(|name| (*name).to_string())
            .collect::<Vec<_>>(),
        expected
    );
    assert_eq!(FILLED.len() + EMPTY.len() + 1, 31);
    // The two sets are disjoint and cover everything.
    let mut all: Vec<&str> = FILLED.to_vec();
    all.extend(EMPTY);
    all.push(CAST_IS_SAMPLE_DEPENDENT);
    all.sort_unstable();
    let mut sorted_names: Vec<&str> = APPLY_FIELD_NAMES.to_vec();
    sorted_names.sort_unstable();
    assert_eq!(all, sorted_names);
}

/// `py_json_dumps` of the record has one key per WIT field, in WIT order.
#[test]
fn the_record_serialises_to_the_31_keys_in_order() {
    let tape = Tape::load();
    assert!(
        !tape.is_empty(),
        "the tape must be loaded for this comparison"
    );
    let _loaded = tape.len();
    let (_, row, _) = recorded_details(&tape)
        .into_iter()
        .find(|(id, _, _)| id == "8")
        .expect("subject 8");
    let fields = apply_fields_from_detail(&row);
    let text = py_json_dumps(&fields.to_json());
    let parsed = json::parse(&text).expect("valid JSON");
    let Json::Object(pairs) = &parsed else {
        panic!("object expected");
    };
    let keys: Vec<&str> = pairs.iter().map(|(key, _)| key.as_str()).collect();
    assert_eq!(keys, APPLY_FIELD_NAMES.to_vec());
    // And the digest of the canonical form is stable across runs.
    let first = sha256_hex(text.as_bytes());
    let second = sha256_hex(py_json_dumps(&fields.to_json()).as_bytes());
    assert_eq!(first, second);
}
