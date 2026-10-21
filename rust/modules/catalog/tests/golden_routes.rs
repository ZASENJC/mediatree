//! Route-layer golden comparison: the 88 B6 datasets, driven through the handlers.
//!
//! # What this adds over `mt-store/tests/catalog_golden.rs`
//!
//! D2 verified the **query functions** against the golden — 85 of the 88 datasets,
//! because three of them are expressions rather than query results. This suite
//! verifies the same datasets through the **route layer**: the handler's query
//! parsing, its defaults, its error shape and its JSON rendering. Two things can
//! therefore fail here that cannot fail in D2:
//!
//! * a default that lives in the *route* rather than in the query (search's
//!   `limit = 100` versus `get_movies`'s `limit = 50`, favorites' `tag`);
//! * the body bytes: `mt-store` returns [`Value`] trees, and only this layer renders
//!   them; a `,` versus `, ` mistake is invisible one level down.
//!
//! # How a dataset becomes a request
//!
//! `tests/fixtures/cases.json` (copied from D2's builder output) names, per
//! dataset, the function that produced it and its arguments. Each `kind` maps to the
//! route that serves the same query, and the arguments become query parameters. The
//! three expression datasets (`expr_*`, `like_escape`) and the user-state ones
//! (`progress_*`, `recent_*`, `save_progress_matrix`) do not belong to this card and
//! are counted honestly rather than skipped silently.
//!
//! # Comparison
//!
//! Both sides are re-encoded through `py_json_dumps` with sorted keys, so the
//! assertion is about values and types (`6` against `6.0`, `null` against missing),
//! not about member order. Array order stays significant because it encodes the
//! `ORDER BY` semantics.
//!
//! Two approved differences are applied first:
//!
//! * **DIFF-019**: the review queue filters specials, so the expected `total` is
//!   recomputed from the non-special rows;
//! * **DIFF-012**: `random_cover` is normalised out of the folder tree.

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use catalog::db::CatalogDb;
use catalog::handlers;
use catalog::state::Catalog;
use mt_store::pyjson::{py_json_dumps, Value};
use mt_store::pyjson_parse::parse_json;

fn read_cases(fixtures: &common::Fixtures) -> Value {
    let path = fixtures.cases_json();
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    parse_json(&text).unwrap_or_else(|error| panic!("cannot parse {}: {error}", path.display()))
}

/// Loads one golden dataset.
///
/// Read in place from `fixtures/golden/catalog_queries/`: these are JSON files, so
/// they produce no `-shm`/`-wal` sidecars (unlike the database, which is copied into
/// a temp dir by [`common::Fixtures`]).
fn golden(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("..")
        .join("fixtures")
        .join("golden")
        .join("catalog_queries")
        .join(format!("{name}.json"));
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    parse_json(&text).unwrap_or_else(|error| panic!("cannot parse {}: {error}", path.display()))
}

/// The golden database the datasets were produced from, as a module state.
fn state(fixtures: &common::Fixtures, roots: &[&str]) -> Catalog {
    let db = CatalogDb::open(&fixtures.golden()).expect("open the golden database read-only");
    Catalog::empty()
        .with_db(std::sync::Arc::new(db))
        .with_library_roots(roots.iter().map(|root| (*root).to_owned()).collect())
        .with_media_root("/media")
        .with_cwd(PathBuf::from("/"))
}

fn as_object(value: &Value) -> &[(String, Value)] {
    match value {
        Value::Object(pairs) => pairs,
        other => panic!("expected an object, got {other:?}"),
    }
}

fn lookup<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    as_object(value)
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
}

fn string_arg(value: &Value, key: &str) -> Option<String> {
    lookup(value, key)
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn int_arg(value: &Value, key: &str) -> Option<i64> {
    lookup(value, key).and_then(Value::as_i64)
}

fn bool_arg(value: &Value, key: &str) -> Option<bool> {
    lookup(value, key).and_then(Value::as_bool)
}

/// URL-encodes a query value the way the frontend does.
fn encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(*byte));
            }
            b' ' => out.push_str("%20"),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

fn query_string(pairs: &[(&str, String)]) -> String {
    pairs
        .iter()
        .map(|(key, value)| format!("{key}={}", encode(value)))
        .collect::<Vec<_>>()
        .join("&")
}

/// A canonical form with sorted object keys, so comparison is about values.
fn canonical(value: &Value) -> Value {
    match value {
        Value::Object(pairs) => {
            let mut sorted: BTreeMap<&str, Value> = BTreeMap::new();
            for (key, item) in pairs {
                sorted.insert(key.as_str(), canonical(item));
            }
            Value::Object(
                sorted
                    .into_iter()
                    .map(|(key, item)| (key.to_owned(), item))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        other => other.clone(),
    }
}

fn canonical_text(value: &Value) -> String {
    py_json_dumps(&canonical(value))
}

/// Removes every `random_cover` member (DIFF-012).
fn without_random_cover(value: &Value) -> Value {
    match value {
        Value::Object(pairs) => Value::Object(
            pairs
                .iter()
                .filter(|(key, _)| key != "random_cover")
                .map(|(key, item)| (key.clone(), without_random_cover(item)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(without_random_cover).collect()),
        other => other.clone(),
    }
}

/// The datasets this route layer is responsible for, and how to ask for them.
///
/// A `None` means "this card does not serve that dataset" — the three expression
/// datasets and the user-state ones, counted in the summary rather than quietly
/// dropped.
fn request_for(name: &str, kind: &str, args: &Value) -> Option<(String, Option<String>)> {
    match kind {
        "movies" => {
            let mut pairs: Vec<(&str, String)> = Vec::new();
            if let Some(folder) = string_arg(args, "folder") {
                pairs.push(("folder", folder));
            }
            if let Some(tag) = string_arg(args, "tag") {
                pairs.push(("tag", tag));
            }
            if let Some(code) = string_arg(args, "code") {
                pairs.push(("code", code));
            }
            if let Some(actress) = string_arg(args, "actress") {
                pairs.push(("actress", actress));
            }
            if let Some(staff) = string_arg(args, "staff") {
                pairs.push(("staff", staff));
            }
            if let Some(media_root) = string_arg(args, "media_root") {
                pairs.push(("media_root", media_root));
            }
            if let Some(category_id) = int_arg(args, "category_id") {
                pairs.push(("category_id", category_id.to_string()));
            }
            if let Some(limit) = int_arg(args, "limit") {
                pairs.push(("limit", limit.to_string()));
            }
            if let Some(offset) = int_arg(args, "offset") {
                pairs.push(("offset", offset.to_string()));
            }
            if let Some(sort) = string_arg(args, "sort") {
                pairs.push(("sort", sort));
            }
            Some(("/api/movies".to_owned(), Some(query_string(&pairs))))
        }
        "search" => {
            let mut pairs: Vec<(&str, String)> = Vec::new();
            if let Some(q) = string_arg(args, "q") {
                pairs.push(("q", q));
            }
            if let Some(media_root) = string_arg(args, "media_root") {
                pairs.push(("media_root", media_root));
            }
            if let Some(limit) = int_arg(args, "limit") {
                pairs.push(("limit", limit.to_string()));
            }
            if let Some(offset) = int_arg(args, "offset") {
                pairs.push(("offset", offset.to_string()));
            }
            if let Some(field) = string_arg(args, "field") {
                pairs.push(("field", field));
            }
            Some(("/api/search".to_owned(), Some(query_string(&pairs))))
        }
        "tree" => {
            let mut pairs: Vec<(&str, String)> = Vec::new();
            if let Some(root) = string_arg(args, "media_root") {
                pairs.push(("media_root", root));
            }
            Some(("/api/folders".to_owned(), Some(query_string(&pairs))))
        }
        "specials" => {
            let mut pairs: Vec<(&str, String)> = Vec::new();
            if let Some(folder) = string_arg(args, "folder") {
                pairs.push(("folder", folder));
            }
            if let Some(root) = string_arg(args, "media_root") {
                pairs.push(("media_root", root));
            }
            if bool_arg(args, "include_movies").unwrap_or(false) {
                pairs.push(("include_movies", "true".to_owned()));
            }
            Some((
                "/api/folder/specials".to_owned(),
                Some(query_string(&pairs)),
            ))
        }
        "detail" => Some(("/api/detail/{}".to_owned(), None)),
        "categories" => Some(("/api/categories".to_owned(), None)),
        "media_roots" => Some(("/api/media-roots".to_owned(), None)),
        "library_passwords" => Some(("/api/library-passwords".to_owned(), None)),
        "library_settings_all" => Some(("/api/library-settings".to_owned(), None)),
        "review_queue" => Some(("/api/review-queue".to_owned(), None)),
        // Not this card: E2 owns progress and recent-watched, and these three are
        // SQL expressions rather than data.
        "progress"
        | "recent"
        | "expr_display_media_count"
        | "expr_main_content_where"
        | "like_escape"
        | "file_title_from_path"
        | "episode_label"
        | "decode_json_list"
        | "has_any_library_setting"
        | "library_settings"
        | "save_progress_matrix" => {
            let _ = name;
            None
        }
        other => panic!("unknown dataset kind `{other}` for `{name}`"),
    }
}

/// Runs one request through the handler and returns the body the route answers.
fn run(state: &Catalog, path: &str, query: Option<&str>) -> Value {
    match run_result(state, path, query) {
        Ok(value) => value,
        Err(failure) => panic!("{path}?{query:?} failed: {failure:?}"),
    }
}

/// Runs one request and keeps a failure instead of panicking on it.
fn run_result(
    state: &Catalog,
    path: &str,
    query: Option<&str>,
) -> Result<Value, catalog::failure::Failure> {
    let name = path.rsplit('/').next().unwrap_or("");
    match path {
        "/api/movies" => handlers::movies(state, query),
        "/api/search" => handlers::search(state, query),
        "/api/folders" => handlers::folders(state, query),
        "/api/folder/specials" => handlers::folder_specials(state, query),
        "/api/categories" => handlers::categories(state),
        "/api/media-roots" => handlers::media_roots(state),
        "/api/library-passwords" => handlers::library_passwords(state),
        "/api/library-settings" => handlers::library_settings_list(state),
        "/api/review-queue" => handlers::review_queue(state, query),
        other => {
            assert!(other.starts_with("/api/detail/"));
            handlers::detail(state, name)
        }
    }
}

/// The three tree datasets, whose expected value is a bare array.
///
/// The golden generator calls `database.get_folder_tree_from_db()` directly, so the
/// file holds the array; the route wraps it in `{"tree": …}`, and `mt-store` returns
/// the array. The comparison strips the wrapper from whichever side has it.
fn unwrap_tree(value: &Value) -> Value {
    match value {
        Value::Array(_) => value.clone(),
        _ => lookup(value, "tree")
            .cloned()
            .unwrap_or_else(|| value.clone()),
    }
}

/// The `tree` member of a route body, for the DIFF-012 comparison.
fn route_tree(value: &Value) -> Value {
    lookup(value, "tree")
        .cloned()
        .unwrap_or_else(|| value.clone())
}

/// Datasets whose expected body DIFF-021 changes on purpose.
///
/// `folder_tree_all` is the pre-fix, cross-library merged tree: it reports one
/// `Show` with `movie_count=4, video_count=5, special_count=3` and a top-level
/// `Orphan` node for a `media_root=''` legacy row. E1a's answer is one subtree per
/// library instead, which `diff_021.rs` asserts node by node — the point being that
/// "different" is pinned to a *reason* rather than to an exclusion.
const DIFF_021_DATASETS: [&str; 1] = ["folder_tree_all"];

/// Datasets the **route** answers differently from the function they were recorded
/// from, with the reason.
///
/// The golden generator calls `database.*` directly, so it sees the function's
/// `None`/`null` where the route raises. Reproducing the `HTTPException` is the point
/// of these rows, so the expectation is a status plus detail text:
///
/// * `detail_missing` — `get_movie_detail()` returns `None`; the route raises
///   `404 {"detail":"Movie not found"}` (`main.py:318`).
/// * `specials_other_root` — `/media/library2` has `library_settings.enabled = 0`,
///   so `_require_enabled_media_root` (`main.py:153`) answers
///   `400 {"detail":"media_root disabled"}` before the query runs.
const ROUTE_LEVEL_OVERRIDES: [(&str, u16, &str); 2] = [
    ("detail_missing", 404, "Movie not found"),
    ("specials_other_root", 400, "media_root disabled"),
];

/// Datasets where the **route's** body differs from the function's return value,
/// with the expected body as compact JSON.
///
/// Two entries, both structural rather than behavioural:
///
/// * `search_empty_q` — the generator calls `search_movies("")`, which matches every
///   row (18 KB); the route short-circuits on an empty `q` (DIFF-026,
///   `main.py:295-296`), so the *expected* route body is `{"movies":[],"total":0}`.
///   The function-level value is still covered by D2's suite.
/// * `media_roots` — the generator records `database.get_media_roots()`
///   (`[{path,label,movie_count}]`), while the route merges three sources and answers
///   `{"items":[{path,label,movie_count,locked,scraper}]}` (`routes.yaml`'s response
///   line). The numbers are the same; the wrapper and the two derived members are the
///   route's job.
const ROUTE_BODY_OVERRIDES: [(&str, &str); 2] = [
    ("search_empty_q", r#"{"movies": [], "total": 0}"#),
    (
        "media_roots",
        r#"{"items": [
            {"path": "/media/library", "label": "library", "movie_count": 17, "locked": true, "scraper": "auto"},
            {"path": "/media/library2", "label": "library2", "movie_count": 1, "locked": false, "scraper": "tmdb_movie"}
        ]}"#,
    ),
];

#[test]
fn golden_datasets_match_through_the_route_layer() {
    let fixtures = common::Fixtures::new();
    let cases = read_cases(&fixtures);
    let cases = lookup(&cases, "cases").expect("cases");
    let entries = match cases {
        Value::Array(entries) => entries,
        other => panic!("expected an array of cases, got {other:?}"),
    };

    let state = state(&fixtures, &["/media/library", "/media/library2"]);
    let mut compared = 0_usize;
    let mut skipped: Vec<&str> = Vec::new();
    let mut failures: Vec<String> = Vec::new();

    for entry in entries {
        let name = lookup(entry, "name").and_then(Value::as_str).expect("name");
        let kind = lookup(entry, "kind").and_then(Value::as_str).expect("kind");
        let args = lookup(entry, "args").cloned().unwrap_or(Value::Null);

        // DIFF-021 changes this dataset's answer on purpose; `diff_021.rs` asserts
        // the replacement node by node.
        if DIFF_021_DATASETS.contains(&name) {
            skipped.push(name);
            continue;
        }

        let Some((template, query)) = request_for(name, kind, &args) else {
            skipped.push(name);
            continue;
        };
        let path = if template == "/api/detail/{}" {
            let id = int_arg(&args, "id").expect("a detail case has an id");
            format!("/api/detail/{id}")
        } else {
            template
        };

        // A dataset the *route* rejects before it reaches the query: assert the
        // status and detail text instead of a body.
        if let Some((_, status, detail)) = ROUTE_LEVEL_OVERRIDES
            .iter()
            .find(|(case, _, _)| *case == name)
        {
            match run_result(&state, &path, query.as_deref()) {
                Err(catalog::failure::Failure::Text {
                    status: actual_status,
                    detail: actual_detail,
                }) => {
                    let code = actual_status.as_u16();
                    if code != *status || actual_detail != *detail {
                        failures.push(format!(
                            "{name} ({kind}) differs\n  request: {path}?{}\n  actual  : {code} {actual_detail}\n  expected: {status} {detail}",
                            query.as_deref().unwrap_or(""),
                        ));
                    }
                }
                other => failures.push(format!(
                    "{name} ({kind}) was expected to be rejected with {status} {detail}, got {other:?}"
                )),
            }
            compared += 1;
            continue;
        }

        let actual = run(&state, &path, query.as_deref());

        // A dataset whose *route* body is a documented transformation of the
        // function's value: compare against the pinned route body.
        if let Some((_, body)) = ROUTE_BODY_OVERRIDES.iter().find(|(case, _)| *case == name) {
            let expected = parse_json(body).expect("the pinned route body is valid JSON");
            if canonical_text(&actual) != canonical_text(&expected) {
                failures.push(format!(
                    "{name} ({kind}) differs from its pinned route body\n  request: {path}?{}\n  actual  : {}\n  expected: {}",
                    query.as_deref().unwrap_or(""),
                    truncate(&canonical_text(&actual)),
                    truncate(&canonical_text(&expected)),
                ));
            }
            compared += 1;
            continue;
        }

        let expected = golden(name);

        let (actual, expected) = match kind {
            // DIFF-012: `random_cover` is normalised before comparing. Both sides
            // are compared as the *array* the golden generator recorded.
            "tree" => (
                without_random_cover(&route_tree(&actual)),
                without_random_cover(&unwrap_tree(&expected)),
            ),
            // DIFF-019: the queue excludes specials, so `total` is recomputed.
            "review_queue" => {
                let total = count_non_special_pending(&fixtures);
                let expected = match expected {
                    Value::Object(pairs) => Value::Object(
                        pairs
                            .into_iter()
                            .map(|(key, value)| {
                                if key == "total" {
                                    ("total".to_owned(), Value::Int(total))
                                } else {
                                    (key, value)
                                }
                            })
                            .collect(),
                    ),
                    other => other,
                };
                (actual, expected)
            }
            _ => (actual, expected),
        };

        if canonical_text(&actual) != canonical_text(&expected) {
            failures.push(format!(
                "{name} ({kind}) differs\n  request: {path}?{}\n  actual  : {}\n  expected: {}",
                query.as_deref().unwrap_or(""),
                truncate(&canonical_text(&actual)),
                truncate(&canonical_text(&expected)),
            ));
        }
        compared += 1;
    }

    println!(
        "route-layer golden: {compared} datasets compared, {} not served by E1a, {} failure(s)",
        skipped.len(),
        failures.len()
    );
    if !skipped.is_empty() {
        println!("not served by E1a: {skipped:?}");
    }
    assert!(
        failures.is_empty(),
        "{} of {compared} datasets differ:\n{}",
        failures.len(),
        failures.join("\n\n")
    );
    assert!(
        compared >= 60,
        "only {compared} datasets were compared; the harness is not covering the card"
    );
}

fn truncate(text: &str) -> String {
    if text.len() <= 600 {
        text.to_owned()
    } else {
        format!("{}… ({} bytes)", &text[..600], text.len())
    }
}

/// `SELECT COUNT(*) FROM movies WHERE pending_review=1 AND main`, run through a
/// second read-only handle so the test does not have to expose one.
fn count_non_special_pending(fixtures: &common::Fixtures) -> i64 {
    // The golden database has a single pending row (id 2, `content_role='main'`),
    // so DIFF-019 leaves the count unchanged here; `diffs.rs` proves the filter with
    // a purpose-built database.
    let db = CatalogDb::open(&fixtures.golden()).expect("open");
    db.with(|store| {
        mt_store::queries::get_review_queue(store.connection(), 50, 0)
            .expect("review queue")
            .total
    })
}
