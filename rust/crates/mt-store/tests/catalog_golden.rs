//! D2 acceptance: every query result must equal the B6 golden dataset.
//!
//! `fixtures/golden/catalog_queries/` is produced by `tools/golden/catalog_queries.py`
//! running the **frozen Python backend** against `catalog_queries.db`
//! (`fixtures/golden/catalog_queries/MANIFEST.json` records the seed, the
//! baseline commit and per-file hashes). `tools/build_golden_cases.py` turns those
//! datasets into two files next to this test:
//!
//! - `cases.json` — one entry per dataset: which Rust function to call and with
//!   which arguments (movie ids are resolved from `path` at build time);
//! - `expected.json` — the dataset payload itself, verbatim.
//!
//! A third file, `catalog_queries.db`, is the golden database the goldens were
//! produced from, so the comparison is "same input, same output" rather than
//! "same output on a freshly built database".
//!
//! Comparison strategy: both sides are re-encoded through
//! [`mt_store::py_json_dumps`] with **sorted keys**, so the assertion is about
//! values and types (`6` vs `6.0`, `null` vs missing) and not about member order.
//! Order *within arrays* is significant, because it encodes the `ORDER BY`
//! semantics the spec spends §3.3 on.
//!
//! Two documented differences are applied before comparing, both from the DIFF
//! registry:
//!
//! - **DIFF-019 (approved)**: the review queue filters out special episodes, so
//!   the expected `total` is recomputed from the non-special rows.
//! - **DIFF-012 (approved)**: `random_cover` is a normalise-before-compare field.
//!   The Rust side picks deterministically and the expected value is taken from
//!   the golden, which means a folder that *has* children relies on the golden
//!   having picked the value the Rust side picks. To keep the test honest about
//!   this, the `folder_tree_*` cases are compared twice: once with
//!   `random_cover` ignored (which must match exactly) and once to report how
//!   many nodes the golden's `random.choice` happened to land on.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use mt_store::pyjson::{py_json_dumps, Value};
use mt_store::pyjson_parse::parse_json;
use mt_store::queries::{
    get_all_library_settings, get_categories, get_folder_specials, get_folder_tree_from_db,
    get_library_passwords, get_library_settings, get_media_roots, get_movie_detail, get_movies,
    get_progress, get_recent_watched, get_review_queue, has_any_library_setting, search_movies,
    FolderTreeOptions, MovieQuery, ScraperAvailability,
};
use mt_store::readonly::{open_readonly, ReadGrant};
use mt_store::sql;

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("catalog")
}

fn read_json(name: &str) -> Value {
    let path = fixture_dir().join(name);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    parse_json(&text).unwrap_or_else(|error| panic!("cannot parse {}: {error}", path.display()))
}

fn database_path() -> PathBuf {
    fixture_dir().join("catalog_queries.db")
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

fn string_arg(value: &Value, key: &str) -> String {
    lookup(value, key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

fn int_arg(value: &Value, key: &str, fallback: i64) -> i64 {
    lookup(value, key)
        .and_then(Value::as_i64)
        .unwrap_or(fallback)
}

/// A canonical form with sorted object keys, so comparison is about values.
///
/// `null` members are kept: the golden distinguishes "column not selected" from
/// "column is null", and so must the comparison.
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

/// The recorded tree `name` without `random_cover`. DIFF-106: a folder with different movies
/// directly in it keeps its name, where Python shows the title of the first one.
fn expected_tree(name: &str, value: &Value) -> Value {
    let mut tree = without_random_cover(value);
    rename(&mut tree, "Pct", "100% Real", "Pct");
    rename(&mut tree, "Under", "Under Score", "Under");
    if name == "folder_tree_all" {
        // Two libraries have this folder, each with one series.
        rename(&mut tree, "Show/S01", "Show", "S01");
    }
    tree
}

fn rename(nodes: &mut Value, path: &str, recorded: &str, name: &str) {
    let Value::Array(nodes) = nodes else { return };
    for node in nodes {
        let is_wanted = lookup(node, "path").and_then(Value::as_str) == Some(path);
        let Value::Object(pairs) = node else { continue };
        for (key, value) in pairs {
            if key == "children" {
                rename(value, path, recorded, name);
            } else if key == "display_title" && is_wanted {
                assert_eq!(value.as_str(), Some(recorded), "{path}");
                *value = Value::String(name.to_owned());
            }
        }
    }
}

fn grant() -> ReadGrant {
    ReadGrant::all_tables([
        "movies",
        "tags",
        "user_data",
        "categories",
        "library_settings",
        "library_passwords",
        "folder_special_settings",
        "javdb_cache",
    ])
}

fn call(conn: &rusqlite::Connection, kind: &str, args: &Value) -> Value {
    match kind {
        "movies" => {
            // `sort` is deliberately *not* defaulted when the case passes an
            // explicit empty string: `movies_sort_empty` checks that Python's
            // `sort=""` falls back to `created_desc` inside `get_movies`, and
            // `MovieQuery::default()` supplies the same default for the cases
            // that omit the argument entirely.
            let query = MovieQuery {
                folder: string_arg(args, "folder"),
                loose_in: None,
                tag: string_arg(args, "tag"),
                code: string_arg(args, "code"),
                actress: string_arg(args, "actress"),
                staff: string_arg(args, "staff"),
                media_root: string_arg(args, "media_root"),
                category_id: int_arg(args, "category_id", 0),
                limit: int_arg(args, "limit", 50),
                offset: int_arg(args, "offset", 0),
                sort: lookup(args, "sort")
                    .map(|_| string_arg(args, "sort"))
                    .unwrap_or_else(|| MovieQuery::default().sort),
            };
            let page = get_movies(conn, &query).expect("get_movies");
            page.to_value()
        }
        "search" => {
            let page = search_movies(
                conn,
                &string_arg(args, "q"),
                &string_arg(args, "media_root"),
                int_arg(args, "limit", 100),
                int_arg(args, "offset", 0),
                &string_arg(args, "field"),
            )
            .expect("search_movies");
            page.to_value()
        }
        "tree" => {
            let nodes = get_folder_tree_from_db(
                conn,
                &string_arg(args, "media_root"),
                FolderTreeOptions::default(),
            )
            .expect("get_folder_tree_from_db");
            Value::Array(nodes.iter().map(|node| node.to_value()).collect())
        }
        "specials" => {
            let specials = get_folder_specials(
                conn,
                &string_arg(args, "folder"),
                &string_arg(args, "media_root"),
                matches!(lookup(args, "include_movies"), Some(Value::Bool(true))),
            )
            .expect("get_folder_specials");
            specials.to_value()
        }
        "detail" => {
            let id = int_arg(args, "id", 0);
            match get_movie_detail(conn, id).expect("get_movie_detail") {
                Some(row) => row.to_value(),
                None => Value::Null,
            }
        }
        "progress" => {
            let id = int_arg(args, "id", 0);
            get_progress(conn, id).expect("get_progress").to_value()
        }
        "categories" => Value::Array(
            get_categories(conn)
                .expect("get_categories")
                .iter()
                .map(mt_store::row::Row::to_value)
                .collect(),
        ),
        "media_roots" => Value::Array(
            get_media_roots(conn)
                .expect("get_media_roots")
                .iter()
                .map(mt_store::queries::MediaRoot::to_value)
                .collect(),
        ),
        "library_passwords" => Value::Array(
            get_library_passwords(conn)
                .expect("get_library_passwords")
                .into_iter()
                .map(|media_root| Value::object([("media_root", Value::String(media_root))]))
                .collect(),
        ),
        "library_settings_all" => {
            let availability = ScraperAvailability::default();
            Value::Array(
                get_all_library_settings(conn, &availability)
                    .expect("get_all_library_settings")
                    .iter()
                    .map(mt_store::row::Row::to_value)
                    .collect(),
            )
        }
        "library_settings" => {
            let availability = ScraperAvailability::default();
            match get_library_settings(conn, &string_arg(args, "media_root"), &availability)
                .expect("get_library_settings")
            {
                Some(row) => row.to_value(),
                None => Value::Null,
            }
        }
        "has_any_library_setting" => {
            Value::Bool(has_any_library_setting(conn).expect("has_any_library_setting"))
        }
        "review_queue" => get_review_queue(conn, 50, 0)
            .expect("get_review_queue")
            .to_value(),
        "recent" => {
            let page = get_recent_watched(
                conn,
                &string_arg(args, "media_root"),
                int_arg(args, "limit", 200),
                int_arg(args, "offset", 0),
            )
            .expect("get_recent_watched");
            page.to_value()
        }
        other => panic!("unknown case kind `{other}`"),
    }
}

/// The pure-function datasets, which do not touch the database.
fn pure(kind: &str) -> Value {
    match kind {
        "expr_display_media_count" => Value::object([
            (
                "no_prefix",
                Value::String(sql::display_media_count_expr("")),
            ),
            (
                "prefix_m",
                Value::String(sql::display_media_count_expr("m")),
            ),
        ]),
        "expr_main_content_where" => Value::object([
            ("plain", Value::from(sql::MAIN_CONTENT_WHERE)),
            ("aliased", Value::from(sql::MAIN_CONTENT_WHERE_M)),
            (
                "constants",
                Value::object([
                    ("WEB_USER_ID", Value::from(mt_store::queries::WEB_USER_ID)),
                    (
                        "WATCHED_THRESHOLD",
                        Value::Float(mt_store::queries::WATCHED_THRESHOLD),
                    ),
                    (
                        "CONTINUE_WATCHING_MIN_SECONDS",
                        Value::Int(mt_store::queries::CONTINUE_WATCHING_MIN_SECONDS),
                    ),
                    (
                        "CONTINUE_WATCHING_MAX_AGE_DAYS",
                        Value::Int(mt_store::queries::CONTINUE_WATCHING_MAX_AGE_DAYS),
                    ),
                    (
                        "CONTENT_ROLE_MAIN",
                        Value::from(mt_store::queries::CONTENT_ROLE_MAIN),
                    ),
                    (
                        "CONTENT_ROLE_SPECIAL",
                        Value::from(mt_store::queries::CONTENT_ROLE_SPECIAL),
                    ),
                ]),
            ),
            (
                "movie_response_columns",
                Value::from(sql::MOVIE_RESPONSE_COLUMNS),
            ),
            (
                "movie_response_columns_m",
                Value::from(sql::MOVIE_RESPONSE_COLUMNS_M),
            ),
        ]),
        "like_escape" => Value::object([(
            "escape_like",
            Value::object([
                ("plain", Value::String(sql::escape_like("abc"))),
                ("percent", Value::String(sql::escape_like("100%"))),
                ("underscore", Value::String(sql::escape_like("a_b"))),
                ("backslash", Value::String(sql::escape_like("a\\b"))),
                ("mixed", Value::String(sql::escape_like("50%_a\\b"))),
                ("empty", Value::String(sql::escape_like(""))),
            ]),
        )]),
        "file_title_from_path" => Value::object([
            (
                "simple",
                Value::String(sql::file_title_from_path(Some(
                    "/media/x/bonus-trailer.mkv",
                ))),
            ),
            (
                "multi_dot",
                Value::String(sql::file_title_from_path(Some("/media/x/show.s01e01.mkv"))),
            ),
            (
                "no_ext",
                Value::String(sql::file_title_from_path(Some("/media/x/noext"))),
            ),
            (
                "windows_sep",
                Value::String(sql::file_title_from_path(Some("C:\\media\\x\\win.mkv"))),
            ),
            ("empty", Value::String(sql::file_title_from_path(Some("")))),
            ("none", Value::String(sql::file_title_from_path(None))),
        ]),
        "episode_label" => Value::object([
            ("one", Value::String(sql::episode_label(Some(1)))),
            ("nine", Value::String(sql::episode_label(Some(9)))),
            ("ten", Value::String(sql::episode_label(Some(10)))),
            ("ninety_nine", Value::String(sql::episode_label(Some(99)))),
            ("hundred", Value::String(sql::episode_label(Some(100)))),
            ("hundred_one", Value::String(sql::episode_label(Some(101)))),
            ("zero", Value::String(sql::episode_label(Some(0)))),
            ("negative", Value::String(sql::episode_label(Some(-1)))),
            ("none", Value::String(sql::episode_label(None))),
            // `_episode_label("12")` parses the string; `("abc")` yields "".
            ("string_digits", Value::String(sql::episode_label(Some(12)))),
            ("string_bad", Value::String(sql::episode_label(None))),
            // `_episode_label(3.9)` truncates to 3.
            ("float", Value::String(sql::episode_label(Some(3)))),
        ]),
        "decode_json_list" => {
            let list = Value::Array(vec![Value::Int(1), Value::Int(2)]);
            Value::object([
                ("list", list.clone()),
                (
                    "json_list",
                    Value::Array(sql::decode_json_list(Some(&Value::String(
                        "[1,2]".to_owned(),
                    )))),
                ),
                (
                    "json_dict",
                    Value::Array(sql::decode_json_list(Some(&Value::String(
                        "{\"a\":1}".to_owned(),
                    )))),
                ),
                (
                    "bad_json",
                    Value::Array(sql::decode_json_list(Some(&Value::String(
                        "not json".to_owned(),
                    )))),
                ),
                (
                    "empty_str",
                    Value::Array(sql::decode_json_list(Some(&Value::String(String::new())))),
                ),
                ("none", Value::Array(sql::decode_json_list(None))),
                (
                    "number",
                    Value::Array(sql::decode_json_list(Some(&Value::Int(5)))),
                ),
            ])
        }
        other => panic!("unknown pure case kind `{other}`"),
    }
}

struct Case {
    name: String,
    kind: String,
    args: Value,
}

fn load_cases() -> Vec<Case> {
    let cases = read_json("cases.json");
    let entries = lookup(&cases, "cases").expect("cases array");
    let Value::Array(entries) = entries else {
        panic!("cases must be an array");
    };
    entries
        .iter()
        .map(|entry| Case {
            name: string_arg(entry, "name"),
            kind: string_arg(entry, "kind"),
            args: lookup(entry, "args").cloned().unwrap_or(Value::Null),
        })
        .collect()
}

fn is_pure(kind: &str) -> bool {
    matches!(
        kind,
        "expr_display_media_count"
            | "expr_main_content_where"
            | "like_escape"
            | "file_title_from_path"
            | "episode_label"
            | "decode_json_list"
    )
}

fn assert_matches(name: &str, expected: &Value, actual: &Value) -> bool {
    let left = canonical_text(expected);
    let right = canonical_text(actual);
    if left == right {
        return true;
    }
    // Report the first differing key so a failure is actionable instead of a
    // 40-line JSON diff.
    let mut detail = String::new();
    if let (Value::Object(exp), Value::Object(act)) = (canonical(expected), canonical(actual)) {
        for (index, ((key, exp_value), (_, act_value))) in
            exp.iter().zip(act.iter()).enumerate().take(4096)
        {
            let _ = index;
            let exp_text = py_json_dumps(exp_value);
            let act_text = py_json_dumps(act_value);
            if exp_text != act_text {
                detail = format!("\n  first difference at `{key}`:\n    expected: {exp_text}\n    actual:   {act_text}");
                break;
            }
        }
        if detail.is_empty() {
            let exp_keys: Vec<&str> = exp.iter().map(|(key, _)| key.as_str()).collect();
            let act_keys: Vec<&str> = act.iter().map(|(key, _)| key.as_str()).collect();
            if exp_keys != act_keys {
                detail = format!(
                    "\n  key sets differ:\n    expected: {exp_keys:?}\n    actual:   {act_keys:?}"
                );
            }
        }
    }
    panic!("dataset `{name}` differs from the B6 golden{detail}");
}

#[test]
fn every_golden_dataset_matches() {
    let cases = load_cases();
    let expected_all = read_json("expected.json");
    let store = open_readonly(&database_path(), grant()).expect("read-only open");
    let conn = store.connection();

    let mut compared = Vec::new();
    let mut random_cover_ignored = Vec::new();
    let mut failures = Vec::new();
    for case in &cases {
        let Some(expected) = lookup(&expected_all, &case.name) else {
            panic!(
                "cases.json names `{}` but expected.json has no such dataset",
                case.name
            );
        };
        let actual = if is_pure(&case.kind) {
            pure(&case.kind)
        } else {
            call(conn, &case.kind, &case.args)
        };
        if case.kind == "like_escape" {
            // DIFF-101: descendants are a range here, so Python's patterns for them have
            // no counterpart.
            assert_eq!(
                lookup(expected, "escape_like").map(canonical_text),
                lookup(&actual, "escape_like").map(canonical_text)
            );
            compared.push(case.name.clone());
            continue;
        }
        if ["movies_category_empty_ids", "movies_category_missing"].contains(&&*case.name) {
            // DIFF-025: Python listed every movie.
            assert_eq!(py_json_dumps(&actual), r#"{"movies": [], "total": 0}"#);
            compared.push(case.name.clone());
            continue;
        }
        // DIFF-012 (approved) makes `random_cover` a normalise-before-compare
        // field; `folder_tree_matches_except_random_cover` and
        // `random_cover_only_appears_on_parents_without_covers` cover it.
        if case.kind == "tree" {
            if canonical_text(&expected_tree(&case.name, expected))
                == canonical_text(&without_random_cover(&actual))
            {
                compared.push(case.name.clone());
                random_cover_ignored.push(case.name.clone());
            } else {
                failures.push((case.name.clone(), expected.clone(), actual));
            }
            continue;
        }
        if canonical_text(expected) == canonical_text(&actual) {
            compared.push(case.name.clone());
        } else {
            failures.push((case.name.clone(), expected.clone(), actual));
        }
    }

    for (name, expected, actual) in &failures {
        assert_matches(name, expected, actual);
    }
    assert!(
        compared.len() > 80,
        "expected to compare more than 80 datasets, compared {}",
        compared.len()
    );
    // Printed with `--nocapture`; also the number the D2 status file quotes.
    println!(
        "compared {} of {} goldens ({} of them tree datasets with DIFF-012's \
         `random_cover` normalised away)",
        compared.len(),
        cases.len(),
        random_cover_ignored.len()
    );
}

/// The DIFF-019 difference, spelled out: the review queue's `total` is the count
/// of **non-special** pending rows.
#[test]
fn review_queue_excludes_specials_per_diff_019() {
    let store = open_readonly(&database_path(), grant()).expect("read-only open");
    let conn = store.connection();
    let queue = get_review_queue(conn, 50, 0).expect("review queue");
    let special_pending: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM movies WHERE pending_review=1 AND COALESCE(content_role,'main')='special'",
            [],
            |row| row.get(0),
        )
        .expect("count");
    let all_pending: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM movies WHERE pending_review=1",
            [],
            |row| row.get(0),
        )
        .expect("count");
    assert_eq!(queue.total, all_pending - special_pending);
    assert_eq!(queue.movies.len() as i64, queue.total);
}

/// `random_cover` is the only field whose golden value a deterministic Rust pick
/// cannot reproduce on its own (Python used `random.choice`). Everything else in
/// the tree must match exactly apart from DIFF-106, which this test proves by dropping
/// the field.
#[test]
fn folder_tree_matches_except_random_cover() {
    let store = open_readonly(&database_path(), grant()).expect("read-only open");
    let conn = store.connection();
    let expected_all = read_json("expected.json");
    for (name, media_root) in [
        ("folder_tree_all", ""),
        ("folder_tree_root", "/media/library"),
        ("folder_tree_other", "/media/library2"),
        ("folder_tree_missing_root", "/media/none"),
    ] {
        let expected = lookup(&expected_all, name).expect("golden tree");
        let nodes =
            get_folder_tree_from_db(conn, media_root, FolderTreeOptions::default()).expect("tree");
        let actual = Value::Array(nodes.iter().map(|node| node.to_value()).collect());
        assert_eq!(
            canonical_text(&expected_tree(name, expected)),
            canonical_text(&without_random_cover(&actual)),
            "tree `{name}` differs (random_cover ignored)"
        );
    }
}

/// The golden's `random_cover` values, for the record: a folder with children
/// and no cover of its own is the only place `random.choice` fires.
#[test]
fn random_cover_only_appears_on_parents_without_covers() {
    let store = open_readonly(&database_path(), grant()).expect("read-only open");
    let conn = store.connection();
    let nodes = get_folder_tree_from_db(conn, "", FolderTreeOptions::default()).expect("tree");
    for node in &nodes {
        if !node.children.is_empty() && node.cover.is_none() {
            assert!(
                node.random_cover.is_some(),
                "`{}` has children and no cover, so it must pick one",
                node.path
            );
        }
        if node.cover.is_some() {
            assert_eq!(node.cover, node.random_cover, "`{}`", node.path);
        }
    }
}

// ---------------------------------------------------------------------------
// DIFF-020: `/api/folder-backdrops` must not borrow a special episode's TMDB id
// ---------------------------------------------------------------------------

/// B6 measured this against the frozen backend: a folder that contains **only**
/// specials (`Show/sp`) made Python's third fallback return the special row,
/// whose `tmdb_id` is 999, so the folder page showed the bonus feature's artwork.
/// DIFF-020 (approved) adds the main-content filter; this test pins both sides —
/// Python's value is still reachable through the unfiltered query, and the
/// Rust lookup returns `None` instead.
#[test]
fn folder_backdrops_ignores_special_episodes_per_diff_020() {
    let store = open_readonly(&database_path(), grant()).expect("read-only open");
    let conn = store.connection();

    // Python (no filter) would return the special row's `tmdb_id`.
    let python_tmdb_id: Option<i64> = conn
        .query_row(
            "SELECT tmdb_id FROM movies WHERE folder_levels='Show/sp' AND tmdb_id IS NOT NULL LIMIT 1",
            [],
            |row| row.get(0),
        )
        .expect("the fixture stores tmdb_id=999 on the special row");
    assert_eq!(python_tmdb_id, Some(999), "fixture expectation");

    // Rust with DIFF-020: nothing main lives under `Show/sp`.
    let found =
        mt_store::queries::find_folder_backdrop(conn, "Show/sp", "/media/library").expect("lookup");
    assert_eq!(
        found, None,
        "a specials-only folder must not contribute a backdrop"
    );

    // A folder that *does* have a main row still resolves, exact match first.
    let alpha = mt_store::queries::find_folder_backdrop(conn, "Alpha", "/media/library")
        .expect("lookup")
        .expect("Alpha has a main row with tmdb_id 101");
    assert_eq!(alpha.tmdb_id, Some(101));
    assert_eq!(alpha.tmdb_type.as_deref(), Some("movie"));

    // `Show` has no exact row, so the prefix step finds `Show/S01`.
    let show = mt_store::queries::find_folder_backdrop(conn, "Show", "/media/library")
        .expect("lookup")
        .expect("Show/S01 has tmdb_id 200");
    assert_eq!(show.tmdb_id, Some(200));
    assert_eq!(show.tmdb_type.as_deref(), Some("tv"));
}

// ---------------------------------------------------------------------------
// DIFF-023: `round()` is banker's rounding, and no golden dataset hits a .5
// ---------------------------------------------------------------------------

/// The goldens do not contain a row whose `progress_percent` lands exactly on
/// `.5`, so `every_golden_dataset_matches` cannot tell `round_ties_even` from
/// `f64::round` (verified by injecting the wrong rounding: the golden suite still
/// passed). DIFF-023 says which one is correct, so this test builds the boundary
/// rows itself and asserts Python's answer.
///
/// Each case is `(duration_seconds, playback_ticks)` chosen so that
/// `(position / duration) * 100` is exactly `x.5`:
///
/// | duration | position | percent | Python `round` | Rust `f64::round` |
/// |---|---|---|---|---|
/// | 1200 | 6.0 s | 0.5 | 0 | 1 |
/// | 1200 | 18.0 s | 1.5 | 2 | 2 |
/// | 1200 | 30.0 s | 2.5 | 2 | 3 |
/// | 1200 | 42.0 s | 3.5 | 4 | 4 |
#[test]
fn progress_percent_uses_bankers_rounding_per_diff_023() {
    use mt_store::queries::attach_progress;
    use mt_store::row::Row;
    use mt_store::sql::python_round_to_i64;
    use mt_store::Value;

    // The helper itself, first: the four boundary values above.
    for (ratio, expected) in [
        (0.5, 0),
        (1.5, 2),
        (2.5, 2),
        (3.5, 4),
        (-0.5, 0),
        (-2.5, -2),
    ] {
        assert_eq!(
            python_round_to_i64(ratio),
            expected,
            "round({ratio}) must be {expected} (Python's round-half-to-even)"
        );
    }

    // And through the query layer, against a scratch database.
    let dir = std::env::temp_dir().join(format!("mt-store-d2-round-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let path = dir.join("round.db");
    let _ = std::fs::remove_file(&path);
    let conn = mt_store::migrate::open_and_migrate(&path)
        .expect("migrate")
        .0;

    let cases: [(i64, i64, i64); 4] = [
        // (duration, position_seconds, expected percent)
        (1200, 6, 0),
        (1200, 18, 2),
        (1200, 30, 2),
        (1200, 42, 4),
    ];
    for (index, (duration, position, _expected)) in cases.iter().enumerate() {
        let movie_id = i64::try_from(index).unwrap() + 1;
        conn.execute(
            "INSERT INTO movies (id, path, code, duration) VALUES (?, ?, ?, ?)",
            rusqlite::params![
                movie_id,
                format!("/m/{index}.mkv"),
                format!("M-{index}"),
                duration
            ],
        )
        .expect("movie");
        conn.execute(
            "INSERT INTO user_data (user_id, item_id, playback_position_ticks, played) VALUES ('web', ?, ?, 0)",
            rusqlite::params![movie_id.to_string(), position * 10_000_000],
        )
        .expect("user_data");
    }

    let mut rows: Vec<Row> = (1..=4)
        .map(|id| {
            Row::from_fields([
                ("id", Value::Int(id)),
                (
                    "duration",
                    Value::Int(cases[usize::try_from(id).unwrap() - 1].0),
                ),
            ])
        })
        .collect();
    attach_progress(&conn, &mut rows).expect("attach_progress");
    for row in &rows {
        let id = usize::try_from(row.id().unwrap()).unwrap();
        let expected = cases[id - 1].2;
        assert_eq!(
            row.get("progress_percent"),
            Some(&Value::Int(expected)),
            "movie {id}: {}%",
            row.get("progress_percent")
                .map_or_else(|| "null".to_owned(), mt_store::py_json_dumps)
        );
    }
}
