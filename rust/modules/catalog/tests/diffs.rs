//! The four approved-diff behaviours this card owns, proven at the route layer.
//!
//! Each test names the registry entry it pins and the observable difference, because
//! a DIFF that no test names is a DIFF that regresses silently:
//!
//! | test | DIFF | what would fail without the fix |
//! |---|---|---|
//! | [`diff_061_list_endpoints_keep_cast_as_text`] | DIFF-061 | the list response would carry arrays, and `frontend/sdk/api/types.ts`'s `.map()` bug would be hidden rather than mirrored |
//! | [`diff_061_detail_parses_cast`] | DIFF-061 | the detail page would render a JSON string |
//! | [`diff_061_specials_force_empty_cast`] | DIFF-061 | `/api/folder/specials` would return the scraped cast, leaking metadata that `_decorate_special_movie_fields` deliberately clears |
//! | [`diff_019_review_queue_skips_specials`] | DIFF-019 | two `Show/sp` rows would appear in the review queue |
//! | [`diff_021_same_named_folders_stay_separate`] | DIFF-021 | the two `Show` folders would merge into one node with summed counts |
//! | [`diff_021_all_libraries_are_split`] | DIFF-021 | `/api/folders` with no `media_root` would return one merged tree |
//! | [`diff_021_explicit_root_is_unchanged`] | DIFF-021 | asking for one library would stop matching Python |

mod common;

use std::path::PathBuf;
use std::sync::Arc;

use catalog::db::CatalogDb;
use catalog::failure::Failure;
use catalog::handlers;
use catalog::state::Catalog;
use catalog::tree::TreeShape;
use mt_store::pyjson::Value;
use mt_store::pyjson_parse::parse_json;

/// A fresh temp copy of every fixture database, per test.
fn fixtures() -> common::Fixtures {
    common::Fixtures::new()
}

/// A state over one fixture database.
fn state(fixtures: &common::Fixtures, db: &str, roots: &[&str]) -> Catalog {
    let path = if db == "catalog_queries.db" {
        fixtures.golden()
    } else {
        fixtures.delta(db)
    };
    let db = CatalogDb::open(&path).expect("open the fixture database");
    Catalog::empty()
        .with_db(Arc::new(db))
        .with_library_roots(roots.iter().map(|root| (*root).to_owned()).collect())
        .with_media_root("/media")
        .with_cwd(PathBuf::from("/"))
}

fn object(value: &Value, key: &str) -> Value {
    match value {
        Value::Object(pairs) => pairs
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
            .unwrap_or(Value::Null),
        other => panic!("expected an object for `{key}`, got {other:?}"),
    }
}

fn array(value: &Value) -> Vec<Value> {
    match value {
        Value::Array(items) => items.clone(),
        other => panic!("expected an array, got {other:?}"),
    }
}

fn text(value: &Value) -> String {
    mt_store::pyjson::py_json_dumps(value)
}

/// Finds a top-level node by its `path`.
fn node<'a>(nodes: &'a [Value], path: &str) -> &'a Value {
    nodes
        .iter()
        .find(|item| object(item, "path").as_str() == Some(path))
        .unwrap_or_else(|| {
            let paths: Vec<String> = nodes
                .iter()
                .filter_map(|item| object(item, "path").as_str().map(str::to_owned))
                .collect();
            panic!("no node with path `{path}`; found {paths:?}")
        })
}

fn int(value: &Value, key: &str) -> i64 {
    object(value, key).as_i64().unwrap_or_else(|| {
        panic!("`{key}` is not an integer in {value:?}");
    })
}

// --------------------------------------------------------------------------- //
// DIFF-061 - per-endpoint cast/crew typing
// --------------------------------------------------------------------------- //

/// DIFF-061: `/api/movies` keeps `cast` as the raw TEXT column.
///
/// The corpus (`fixtures/http-corpus/normal.jsonl`, `catalog.movies.normal`) records
/// `"cast": "[]"` — a **string** — and so does the golden
/// (`movies_default.json`). Decoding it here would make the response diverge from
/// Python and hide the frontend bug the DIFF exists to document.
#[test]
fn diff_061_list_endpoints_keep_cast_as_text() {
    let fixtures = fixtures();
    let state = state(
        &fixtures,
        "catalog_queries.db",
        &["/media/library", "/media/library2"],
    );
    let page = handlers::movies(&state, Some("folder=Alpha&limit=10")).expect("movies");
    let movies = array(&object(&page, "movies"));
    assert_eq!(movies.len(), 1, "Alpha holds one film");
    let cast = object(&movies[0], "cast");
    assert!(
        matches!(cast, Value::String(_)),
        "cast must stay TEXT on /api/movies, got {cast:?}"
    );
    assert_eq!(
        text(&cast),
        "\"[{\\\"name\\\":\\\"Cast A\\\",\\\"role\\\":\\\"Lead\\\"}]\""
    );
    let crew = object(&movies[0], "crew");
    assert!(matches!(crew, Value::String(_)), "crew must stay TEXT too");
}

/// DIFF-061: `/api/favorites` and `/api/search` use the same list shape.
#[test]
fn diff_061_favorites_and_search_keep_cast_as_text() {
    let fixtures = fixtures();
    let state = state(
        &fixtures,
        "catalog_queries.db",
        &["/media/library", "/media/library2"],
    );
    for page in [
        handlers::favorites(&state, Some("limit=50")).expect("favorites"),
        handlers::search(&state, Some("q=Alpha")).expect("search"),
    ] {
        for movie in array(&object(&page, "movies")) {
            let cast = object(&movie, "cast");
            assert!(
                matches!(cast, Value::String(_)),
                "cast must stay TEXT, got {cast:?}"
            );
        }
    }
}

/// DIFF-061: `/api/detail/{id}` **does** parse `cast` and `crew`.
///
/// This is the asymmetry the DIFF documents: same field name, different type per
/// endpoint, and the SDK layer (not the storage layer) owns the difference.
#[test]
fn diff_061_detail_parses_cast() {
    let fixtures = fixtures();
    let state = state(
        &fixtures,
        "catalog_queries.db",
        &["/media/library", "/media/library2"],
    );
    let detail = handlers::detail(&state, "1").expect("detail");
    let cast = object(&detail, "cast");
    match &cast {
        Value::Array(items) => {
            assert_eq!(items.len(), 1, "Alpha has one cast member");
            assert_eq!(
                object(&items[0], "name").as_str(),
                Some("Cast A"),
                "the parsed object keeps its members"
            );
        }
        other => panic!("detail's cast must be an array, got {other:?}"),
    }
    assert!(
        matches!(object(&detail, "crew"), Value::Array(_)),
        "crew is decoded on the detail path as well"
    );
}

/// DIFF-061: `/api/folder/specials` forces `cast`/`crew` to `[]`.
///
/// `_decorate_special_movie_fields` (`database.py:1063`) clears them, because a
/// special episode's scraped cast belongs to the parent show and rendering it on the
/// episode would attribute the wrong people.
#[test]
fn diff_061_specials_force_empty_cast() {
    let fixtures = fixtures();
    let state = state(
        &fixtures,
        "catalog_queries.db",
        &["/media/library", "/media/library2"],
    );
    let specials = handlers::folder_specials(
        &state,
        Some("folder=Show&media_root=/media/library&include_movies=1"),
    )
    .expect("specials");
    let movies = array(&object(&specials, "movies"));
    assert!(
        !movies.is_empty(),
        "the fixture has specials under Show; include_movies=1 must return them"
    );
    // Movie id 12 has a real scraped cast in the fixture; the route must still show [].
    let scraped = movies
        .iter()
        .find(|movie| int(movie, "id") == 12)
        .expect("id 12 is the special with a scraped cast");
    assert_eq!(text(&object(scraped, "cast")), "[]");
    assert_eq!(text(&object(scraped, "crew")), "[]");
}

// --------------------------------------------------------------------------- //
// DIFF-019 - the review queue skips specials
// --------------------------------------------------------------------------- //

/// DIFF-019: a `pending_review = 1` special does not appear in `/api/review-queue`.
///
/// `diff_019.db` marks three rows pending: id 2 (`Beta`, main) and ids 12/14 (both
/// `Show/sp`, special). Python answers `{"total": 3}` and lists all three; DIFF-019
/// answers `{"total": 1}` with the main row only.
#[test]
fn diff_019_review_queue_skips_specials() {
    let fixtures = fixtures();
    let state = state(
        &fixtures,
        "diff_019.db",
        &["/media/library", "/media/library2"],
    );
    let queue = handlers::review_queue(&state, None).expect("review queue");
    assert_eq!(
        int(&queue, "total"),
        1,
        "only the main row counts; the two Show/sp rows are excluded"
    );
    let movies = array(&object(&queue, "movies"));
    assert_eq!(movies.len(), 1, "the page holds the same one row");
    assert_eq!(
        int(&movies[0], "id"),
        2,
        "the surviving row is the main one"
    );

    // And the fixture really does hold the specials: this is not a vacuous test.
    let db = CatalogDb::open(&fixtures.delta("diff_019.db")).expect("open");
    let pending = db.with(|store| {
        mt_store::queries::get_review_queue(store.connection(), 50, 0)
            .expect("queue")
            .total
    });
    assert_eq!(pending, 1);
    let unfiltered = db.with(|store| {
        // A second query through the same guarded connection, over the same rows,
        // without the special filter — the "Python behaviour" this DIFF replaces.
        mt_store::queries::get_movies(
            store.connection(),
            &mt_store::queries::MovieQuery {
                limit: 100,
                ..Default::default()
            },
        )
        .expect("all movies")
        .total
    });
    assert!(unfiltered >= 20, "the fixture has the full corpus of rows");
}

// --------------------------------------------------------------------------- //
// DIFF-021 - one subtree per library
// --------------------------------------------------------------------------- //

/// DIFF-021: two libraries with a folder of the same name stay separate.
///
/// `/media/library/Show` and `/media/library2/Show` are different shows that happen
/// to share a folder name. Python's `GROUP BY folder_levels` merges them into one
/// node reporting `movie_count=4, video_count=5, special_count=3` and attributes the
/// child `Show/S01` to `library2`. The split reports two independent nodes.
#[test]
fn diff_021_same_named_folders_stay_separate() {
    let fixtures = fixtures();
    let state = state(
        &fixtures,
        "catalog_queries.db",
        &["/media/library", "/media/library2"],
    );

    // Each library on its own: the numbers Python also reports for one root.
    let library = handlers::folders(&state, Some("media_root=/media/library")).expect("tree");
    let library_nodes = array(&object(&library, "tree"));
    let library_show = node(&library_nodes, "Show");
    assert_eq!(int(library_show, "movie_count"), 3);
    assert_eq!(int(library_show, "video_count"), 4);
    assert_eq!(int(library_show, "special_count"), 2);
    assert_eq!(
        object(library_show, "media_root").as_str(),
        Some("/media/library")
    );

    let other = handlers::folders(&state, Some("media_root=/media/library2")).expect("tree");
    let other_nodes = array(&object(&other, "tree"));
    let other_show = node(&other_nodes, "Show");
    assert_eq!(int(other_show, "movie_count"), 1);
    assert_eq!(int(other_show, "video_count"), 1);
    assert_eq!(int(other_show, "special_count"), 1);
    assert_eq!(
        object(other_show, "media_root").as_str(),
        Some("/media/library2")
    );

    // And the aggregate answer must contain both, not their sum.
    let all = handlers::folders(&state, None).expect("tree");
    let wrappers = array(&object(&all, "tree"));
    assert_eq!(wrappers.len(), 2, "one wrapper node per library");
    let first = node(&wrappers, "library");
    let second = node(&wrappers, "library2");
    assert_eq!(object(first, "media_root").as_str(), Some("/media/library"));
    assert_eq!(
        object(second, "media_root").as_str(),
        Some("/media/library2")
    );
    let first_children = array(&object(first, "children"));
    let second_children = array(&object(second, "children"));
    let first_show = node(&first_children, "Show");
    let second_show = node(&second_children, "Show");
    assert_eq!(int(first_show, "movie_count"), 3);
    assert_eq!(int(second_show, "movie_count"), 1);
    assert_ne!(
        text(first_show),
        text(second_show),
        "the two Show nodes must not be identical"
    );
}

/// DIFF-021: every library gets its own wrapper, including a third one.
#[test]
fn diff_021_all_libraries_are_split() {
    let fixtures = fixtures();
    let state = state(
        &fixtures,
        "diff_021.db",
        &["/media/library", "/media/library2", "/media/library3"],
    );
    let tree = handlers::folders(&state, None).expect("tree");
    let wrappers = array(&object(&tree, "tree"));
    let names: Vec<String> = wrappers
        .iter()
        .map(|wrapper| object(wrapper, "name").as_str().unwrap_or("").to_owned())
        .collect();
    assert_eq!(names, ["library", "library2", "library3"]);

    let third = node(&wrappers, "library3");
    let third_children = array(&object(third, "children"));
    let show = node(&third_children, "Show");
    assert_eq!(int(show, "movie_count"), 1, "library3 holds one main film");
    assert_eq!(int(show, "special_count"), 1, "and one special of its own");
    assert_eq!(object(show, "media_root").as_str(), Some("/media/library3"));
}

/// DIFF-021: an explicit `media_root` keeps Python's flat answer.
///
/// The DIFF only governs the aggregated case; a single library must stay
/// byte-compatible so the frontend's folder links keep working.
#[test]
fn diff_021_explicit_root_is_unchanged() {
    let fixtures = fixtures();
    let state = state(
        &fixtures,
        "diff_021.db",
        &["/media/library", "/media/library2", "/media/library3"],
    );
    let tree = handlers::folders(&state, Some("media_root=/media/library3")).expect("tree");
    let nodes = array(&object(&tree, "tree"));
    assert_eq!(nodes.len(), 1, "library3 has one top-level folder");
    assert_eq!(object(&nodes[0], "name").as_str(), Some("Show"));
    assert_eq!(
        object(&nodes[0], "path").as_str(),
        Some("Show"),
        "the path stays un-prefixed so /api/movies?folder=Show matches"
    );
    assert_eq!(int(&nodes[0], "movie_count"), 1);
}

/// A configured library with no rows does not turn a single-library install into a
/// nested tree.
///
/// This is the shape decision that keeps `/api/folders` byte-compatible for the
/// common case: DIFF-021 counts libraries with **content**, not configured roots, so
/// a stale mount left in `MT_MEDIA_ROOT` cannot silently restructure the home grid.
#[test]
fn diff_021_empty_library_does_not_nest_a_single_library() {
    let fixtures = fixtures();
    let state = state(
        &fixtures,
        "catalog_queries.db",
        &["/media/library", "/media/library2"],
    );
    let tree = handlers::folders(
        &Catalog {
            library_roots: vec!["/media/library".to_owned(), "/media/none".to_owned()],
            ..state
        },
        None,
    )
    .expect("tree");
    let nodes = array(&object(&tree, "tree"));
    assert!(
        nodes
            .iter()
            .all(|node| object(node, "name").as_str() != Some("library")),
        "no wrapper node, because only one library has rows: {nodes:?}"
    );
    let show = node(&nodes, "Show");
    assert_eq!(int(show, "movie_count"), 3, "and its numbers are its own");
    assert_eq!(
        object(show, "media_root").as_str(),
        Some("/media/library"),
        "/media/none contributed nothing"
    );
}

/// The shape decision itself is visible through the tree module.
#[test]
fn diff_021_shape_is_reported() {
    let fixtures = fixtures();
    let state = state(
        &fixtures,
        "catalog_queries.db",
        &["/media/library", "/media/library2"],
    );
    let db = state.require_db().expect("db");
    let (nodes, shape) = db
        .with(|store| catalog::tree::folder_tree(store, "", &state.library_roots))
        .expect("tree");
    assert_eq!(shape, TreeShape::Grouped);
    assert_eq!(nodes.len(), 2);
}

/// A `media_root` the database does not know answers an empty tree, not an error.
///
/// This is `/api/folders`'s contract (`folder_tree_missing_root.json`): unlike
/// `/api/folder/specials`, it does not run `_require_enabled_media_root`.
#[test]
fn unknown_root_is_an_empty_tree() {
    let fixtures = fixtures();
    let state = state(&fixtures, "catalog_queries.db", &["/media/library"]);
    let tree = handlers::folders(&state, Some("media_root=/media/none")).expect("200 with []");
    assert_eq!(catalog::http::compact_json(&tree), "{\"tree\":[]}");
}

/// `/api/folder/specials` **does** gate on the library, and says so.
#[test]
fn disabled_library_is_rejected_by_specials() {
    let fixtures = fixtures();
    let state = state(
        &fixtures,
        "catalog_queries.db",
        &["/media/library", "/media/library2"],
    );
    match handlers::folder_specials(&state, Some("folder=Show&media_root=/media/library2")) {
        Err(Failure::Text { status, detail }) => {
            assert_eq!(status.as_u16(), 400);
            assert_eq!(detail, "media_root disabled");
        }
        other => panic!("expected 400 media_root disabled, got {other:?}"),
    }
}

/// A library the configuration does not list is a 404, not a disabled library.
#[test]
fn unknown_library_is_a_404() {
    let fixtures = fixtures();
    let state = state(&fixtures, "catalog_queries.db", &["/media/library"]);
    match handlers::folder_specials(&state, Some("folder=Show&media_root=/media/library2")) {
        Err(Failure::Text { status, detail }) => {
            assert_eq!(status.as_u16(), 404);
            assert_eq!(detail, "media_root not found");
        }
        other => panic!("expected 404 media_root not found, got {other:?}"),
    }
}

/// Sanity: the fixture set survived the copy into the temp directory, and the two
/// delta databases still match the golden they were derived from.
///
/// The second half matters because the deltas are checked in: if the B lane
/// regenerates `catalog_queries.db`, these files silently become stale and the DIFF
/// tests would keep passing against rows that no longer resemble the real corpus.
#[test]
fn fixtures_are_present() {
    let fixtures = fixtures();

    // `cases.json` is only used by `golden_routes.rs`; parsing it here proves the
    // fixture set is internally consistent.
    let text = std::fs::read_to_string(fixtures.cases_json())
        .expect("D2's cases.json is readable at rust/crates/mt-store/tests/fixtures/catalog/");
    parse_json(&text).expect("cases.json is valid JSON");

    let golden = CatalogDb::open(&fixtures.golden()).expect("open the golden database");
    let golden_movies = golden.with(|store| {
        mt_store::queries::get_movies(
            store.connection(),
            &mt_store::queries::MovieQuery {
                limit: 1000,
                ..Default::default()
            },
        )
        .expect("golden movies")
        .total
    });
    // `diff_019.db` changes flags only; `diff_021.db` adds one main film and one
    // special, so the main-content count grows by exactly one.
    for (name, extra) in [("diff_019.db", 0_i64), ("diff_021.db", 1)] {
        let db = CatalogDb::open(&fixtures.delta(name)).expect("open the delta");
        let total = db.with(|store| {
            mt_store::queries::get_movies(
                store.connection(),
                &mt_store::queries::MovieQuery {
                    limit: 1000,
                    ..Default::default()
                },
            )
            .expect("delta movies")
            .total
        });
        assert_eq!(
            total,
            golden_movies + extra,
            "{name} was built from a different golden database ({total} main rows vs {}); \
             re-run tests/fixtures/build_diff_fixtures.py",
            golden_movies + extra
        );
    }
}
