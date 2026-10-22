//! The 13 read handlers.
//!
//! Each handler is a thin translation of one Python function:
//!
//! | handler | Python | notes |
//! |---|---|---|
//! | [`setup_status`] | `main.py:233` | `needs_setup` + the file-system root list |
//! | [`library_settings_list`] | `main.py:263` | top-level **array**, `scraper` normalised |
//! | [`folders`] | `main.py:288` | DIFF-021 forest |
//! | [`search`] | `main.py:293` | empty `q` short-circuits (DIFF-026) |
//! | [`movies`] | `main.py:300` | DIFF-061: `cast`/`crew` stay TEXT |
//! | [`favorites`] | `main.py:309` | `tag="favorite"`, no `folder` |
//! | [`detail`] | `main.py:315` | DIFF-061: `cast`/`crew` parsed |
//! | [`folder_specials`] | `main.py:615` | DIFF-061: `cast`/`crew` forced to `[]` |
//! | [`media_roots`] | `main.py:766` | merges config roots, DB counts, passwords |
//! | [`library_passwords`] | `main.py:790` | `[{media_root}]`, never a hash |
//! | [`library_verify`] | `main.py:804` | two-level lookup, `ok:true` when no hash |
//! | [`categories`] | `main.py:825` | `movie_ids` decoded |
//! | [`review_queue`] | `main.py:872` | DIFF-019 filter lives in `mt-store` |
//!
//! Every handler is a **synchronous** function of `(&Catalog, query, body)`. That
//! is what makes them testable without a runtime: the suite runs handlers directly
//! and only the wiring test goes through `tower::ServiceExt::oneshot`. Nothing
//! awaits because every query is a blocking SQLite call on a read-only connection —
//! a `spawn_blocking` per list request would add more latency than it saves on a
//! single-user server.
//!
//! # DIFF-061 in one place
//!
//! The three `cast`/`crew` shapes are **not** unified here and must not be:
//! `mt-store` returns exactly what the SQL selected (`cast`/`crew` are TEXT in
//! every list query), only [`detail`] decodes them, and [`folder_specials`] gets
//! `[]` because `decorate_special_movie_fields` overwrites them. A reader who
//! wonders why is one `grep DIFF-061` from the registry entry that says so.

use mt_store::pyjson::Value;
use mt_store::queries::{
    get_all_library_settings, get_categories, get_folder_specials, get_library_password_hash,
    get_library_settings, get_media_roots, get_movie_detail, get_movies, get_review_queue,
    has_any_library_setting, search_movies, MovieQuery, QueryError, ScraperAvailability,
};

use crate::body::parse_dict_body;
use crate::failure::Failure;
use crate::http::QueryParams;
use crate::query::{path_int, Params};
use crate::state::Catalog;

/// Turns any query failure into the frozen 500, logging the diagnostic.
///
/// Generic over the success type so the call sites read `query_or_500(rows)?`
/// whatever the query returns; one wrapper per return type would put the same
/// three lines in ten places.
///
/// # Errors
///
/// [`Failure::Internal`] for any storage error.
pub fn query_or_500<T>(result: Result<T, QueryError>) -> Result<T, Failure> {
    result.map_err(|error| {
        tracing::error!(error = %error, "catalog read query failed");
        Failure::internal()
    })
}

/// `GET /api/setup/status` (`main.py:233`).
///
/// `needs_setup` is "the `library_settings` table is empty", **not** "no admin
/// account exists" — the auth half of setup lives behind `/api/auth/status`.
///
/// # Errors
///
/// A storage failure, or a missing database handle.
pub fn setup_status(state: &Catalog) -> Result<Value, Failure> {
    let db = state.require_db()?;
    let has_settings = query_or_500(db.with(|store| has_any_library_setting(store.connection())))?;
    // Python: `{"needs_setup": not await has_any_library_setting(), ...}` — the
    // negation is easy to lose, and losing it flips the first-run wizard.
    Ok(Value::object([
        ("needs_setup", Value::Bool(!has_settings)),
        ("roots", string_array(&state.library_roots)),
    ]))
}

/// `GET /api/library-settings` (`main.py:263`).
///
/// The response is a **top-level array** (the shape `routes.yaml` records), with
/// `scraper` already normalised by `_valid_scraper`. DIFF-064's
/// `scraper_fallback_from` is E1c's work: it needs the *raw* value, which this
/// response deliberately no longer carries.
///
/// # Errors
///
/// A storage failure, or a missing database handle.
pub fn library_settings_list(state: &Catalog) -> Result<Value, Failure> {
    let db = state.require_db()?;
    let rows = query_or_500(
        db.with(|store| get_all_library_settings(store.connection(), &state.scrapers)),
    )?;
    Ok(Value::Array(
        rows.into_iter().map(|row| row.to_value()).collect(),
    ))
}

/// `GET /api/folders` (`main.py:288`), with DIFF-021's per-library split.
///
/// # Errors
///
/// A storage failure, or a missing database handle.
pub fn folders(state: &Catalog, raw_query: Option<&str>) -> Result<Value, Failure> {
    // `media_root: str = Query("")`
    let media_root = QueryParams::parse(raw_query.unwrap_or("")).string("media_root", "");
    let db = state.require_db()?;
    let (nodes, shape) =
        db.with(|store| crate::tree::folder_tree(store, &media_root, &state.library_roots))?;
    tracing::debug!(
        root = media_root.as_str(),
        nodes = nodes.len(),
        shape = ?shape,
        "served the folder tree"
    );
    Ok(crate::tree::tree_value(&nodes))
}

/// `GET /api/search` (`main.py:293`).
///
/// # Errors
///
/// A 422 for an uncoercible `limit`/`offset`, a storage failure, or a missing
/// database handle.
pub fn search(state: &Catalog, raw_query: Option<&str>) -> Result<Value, Failure> {
    // Signature order: q, media_root, limit, offset, field.
    let mut params = Params::new(raw_query);
    let q = params.string("q", "");
    let media_root = params.string("media_root", "");
    let limit = params.int("limit", 100);
    let offset = params.int("offset", 0);
    let field = params.string("field", "");
    params.finish(())?;

    // DIFF-026: the route short-circuits; `search_movies("")` returns rows.
    if q.is_empty() {
        return Ok(empty_page());
    }

    let db = state.require_db()?;
    let page =
        query_or_500(db.with(|store| {
            search_movies(store.connection(), &q, &media_root, limit, offset, &field)
        }))?;
    Ok(page.to_value())
}

/// `GET /api/movies` (`main.py:300`).
///
/// # Errors
///
/// A 422 for an uncoercible `category_id`/`limit`/`offset`, a storage failure, or a
/// missing database handle.
pub fn movies(state: &Catalog, raw_query: Option<&str>) -> Result<Value, Failure> {
    // Signature order: folder, tag, code, actress, staff, category_id,
    // media_root, sort, limit, offset.
    let mut params = Params::new(raw_query);
    let folder = params.string("folder", "");
    let tag = params.string("tag", "");
    let code = params.string("code", "");
    let actress = params.string("actress", "");
    let staff = params.string("staff", "");
    let category_id = params.int("category_id", 0);
    let media_root = params.string("media_root", "");
    let sort = params.string("sort", "created_desc");
    let limit = params.int("limit", 50);
    let offset = params.int("offset", 0);
    params.finish(())?;

    let db = state.require_db()?;
    let query = MovieQuery {
        folder,
        tag,
        code,
        actress,
        staff,
        media_root,
        category_id,
        limit,
        offset,
        sort,
    };
    let page = query_or_500(db.with(|store| get_movies(store.connection(), &query)))?;
    Ok(page.to_value())
}

/// `GET /api/favorites` (`main.py:309`).
///
/// No `folder` parameter, which is why `get_movies`'s `folder + created_desc`
/// ordering override never applies here (spec §2.4).
///
/// # Errors
///
/// A 422 for an uncoercible `limit`/`offset`, a storage failure, or a missing
/// database handle.
pub fn favorites(state: &Catalog, raw_query: Option<&str>) -> Result<Value, Failure> {
    // Signature order: media_root, sort, limit, offset.
    let mut params = Params::new(raw_query);
    let media_root = params.string("media_root", "");
    let sort = params.string("sort", "created_desc");
    let limit = params.int("limit", 50);
    let offset = params.int("offset", 0);
    params.finish(())?;

    let db = state.require_db()?;
    let query = MovieQuery {
        tag: "favorite".to_owned(),
        media_root,
        sort,
        limit,
        offset,
        ..MovieQuery::default()
    };
    let page = query_or_500(db.with(|store| get_movies(store.connection(), &query)))?;
    Ok(page.to_value())
}

/// `GET /api/detail/{movie_id}` (`main.py:315`).
///
/// DIFF-061: this is the **only** read endpoint whose `cast`/`crew` are JSON
/// arrays, because `get_movie_detail` decodes them (with the comma-split legacy
/// fallback).
///
/// # Errors
///
/// A 422 for a non-integer id, `404 {"detail":"Movie not found"}`, a storage
/// failure, or a missing database handle.
pub fn detail(state: &Catalog, movie_id: &str) -> Result<Value, Failure> {
    let movie_id = path_int("movie_id", movie_id)?;
    let db = state.require_db()?;
    let movie = query_or_500(db.with(|store| get_movie_detail(store.connection(), movie_id)))?;
    match movie {
        Some(row) => Ok(row.to_value()),
        None => Err(Failure::movie_not_found()),
    }
}

/// `GET /api/folder/specials` (`main.py:615`).
///
/// # Errors
///
/// A 422 for an uncoercible `include_movies`, `400 folder required`,
/// `_require_enabled_media_root`'s three rejections, a storage failure, or a
/// missing database handle.
pub fn folder_specials(state: &Catalog, raw_query: Option<&str>) -> Result<Value, Failure> {
    // Signature order: folder, media_root, include_movies.
    let mut params = Params::new(raw_query);
    let folder = params.string("folder", "");
    let media_root = params.string("media_root", "");
    let include_movies = params.bool("include_movies", false);
    params.finish(())?;

    if folder.is_empty() {
        return Err(Failure::text(400, "folder required"));
    }
    let media_root = require_enabled_media_root(state, &media_root)?;

    let db = state.require_db()?;
    let specials = query_or_500(db.with(|store| {
        get_folder_specials(store.connection(), &folder, &media_root, include_movies)
    }))?;
    Ok(specials.to_value())
}

/// `GET /api/media-roots` (`main.py:766`).
///
/// Three sources merge into one item per configured root:
///
/// * the root list itself (filesystem order), which decides membership and order;
/// * `get_media_roots()` for `movie_count` (a root with no rows reports `0`);
/// * `library_passwords` ∪ `library_settings.password_hash` for `locked`, and
///   `library_settings.scraper` for the (already normalised) scraper name.
///
/// With no configured root Python invents one item from `settings.media_root`
/// labelled `media`; that fallback is reproduced verbatim because the setup wizard
/// renders it before the first scan.
///
/// # Errors
///
/// A storage failure, or a missing database handle.
pub fn media_roots(state: &Catalog) -> Result<Value, Failure> {
    let db = state.require_db()?;
    let stats = query_or_500(db.with(|store| get_media_roots(store.connection())))?;
    let passwords = query_or_500(
        db.with(|store| mt_store::queries::get_library_passwords(store.connection())),
    )?;
    let settings = query_or_500(
        db.with(|store| get_all_library_settings(store.connection(), &state.scrapers)),
    )?;

    let mut items: Vec<Value> = Vec::new();
    for root in &state.library_roots {
        let setting = settings
            .iter()
            .find(|row| row.text("media_root") == Some(root.as_str()));
        let movie_count = stats
            .iter()
            .find(|stat| stat.path == *root)
            .map_or(0, |stat| stat.movie_count);
        let has_password = setting
            .and_then(|row| row.text("password_hash"))
            .is_some_and(|hash| !hash.is_empty());
        let scraper = setting
            .and_then(|row| row.text("scraper"))
            .unwrap_or("auto")
            .to_owned();
        let locked = passwords.iter().any(|root_name| root_name == root) || has_password;
        items.push(Value::object([
            ("path", Value::String(root.clone())),
            ("label", Value::String(display_name(root))),
            ("movie_count", Value::Int(movie_count)),
            ("locked", Value::Bool(locked)),
            ("scraper", Value::String(scraper)),
        ]));
    }
    if items.is_empty() {
        items.push(Value::object([
            ("path", Value::String(state.media_root.clone())),
            ("label", Value::String("media".to_owned())),
            ("movie_count", Value::Int(0)),
            ("locked", Value::Bool(false)),
            ("scraper", Value::String("auto".to_owned())),
        ]));
    }
    Ok(Value::object([("items", Value::Array(items))]))
}

/// `GET /api/library-passwords` (`main.py:790`).
///
/// `[{media_root}]`: the hashes never leave the database.
///
/// # Errors
///
/// A storage failure, or a missing database handle.
pub fn library_passwords(state: &Catalog) -> Result<Value, Failure> {
    let db = state.require_db()?;
    let roots = query_or_500(
        db.with(|store| mt_store::queries::get_library_passwords(store.connection())),
    )?;
    Ok(Value::Array(
        roots
            .into_iter()
            .map(|root| Value::object([("media_root", Value::String(root))]))
            .collect(),
    ))
}

/// `POST /api/library-verify` (`main.py:804`).
///
/// The two-level lookup is `verify_library_password_v2` (`database.py:1443`):
/// `library_passwords` first, `library_settings.password_hash` second, and
/// **`true` when neither has a hash** — a library without a password accepts any
/// input, which is the product's current behaviour.
///
/// DIFF-011 keeps the result advisory: nothing on the server enforces a library
/// password, so a `false` here is a UI hint rather than an access decision.
///
/// # The hash upgrade is not written back
///
/// `_verify_password` returns a fresh PBKDF2 hash when it verified a legacy
/// SHA-256 one, and Python writes it to whichever table it read from. Writing needs
/// storaged (ADR-006 centralises writes) and the command lands in E1c, so until
/// then the upgraded hash is **logged and discarded** — never faked as persisted.
///
/// # Errors
///
/// A 422 for a body that is not a JSON object, `400 {"detail":"Bad Request"}` when
/// `media_root` is missing, a storage failure, or a missing database handle.
pub fn library_verify(state: &Catalog, body: &[u8]) -> Result<Value, Failure> {
    let body = parse_dict_body(body)?;
    let media_root = body.exact_string("media_root").unwrap_or("");
    if media_root.is_empty() {
        // `if not mr: raise HTTPException(status_code=400)` — no detail, so
        // FastAPI emits `{"detail":"Bad Request"}`.
        return Err(Failure::bad_request());
    }
    let password = body.exact_string("password").unwrap_or("");

    let db = state.require_db()?;
    let stored = query_or_500(db.with(|store| stored_hash(store, media_root, &state.scrapers)))?;
    let Some(stored) = stored else {
        // Neither table has a hash: any password is accepted.
        return Ok(ok_true());
    };
    let check = mt_auth::verify_password(password, &stored);
    if check.upgraded.is_some() {
        tracing::info!(
            library = media_root,
            "library password verified against a legacy hash; persisting the PBKDF2 upgrade needs \
             the storaged command from E1c, so this card does not write it"
        );
    }
    Ok(Value::object([("ok", Value::Bool(check.valid))]))
}

/// `verify_library_password_v2`'s lookup, without the write-back.
///
/// `library_passwords` first, then `library_settings.password_hash` — the latter
/// through the typed `get_library_settings`, the only `mt-store` function that
/// exposes the column.
///
/// An **empty** hash counts as no hash in both tables, matching
/// `_verify_password(…, "")` → `(True, None)`.
fn stored_hash(
    store: &mt_store::readonly::ReadOnlyStore,
    media_root: &str,
    availability: &ScraperAvailability,
) -> Result<Option<String>, QueryError> {
    if let Some(hash) = get_library_password_hash(store.connection(), media_root)? {
        if !hash.is_empty() {
            return Ok(Some(hash));
        }
    }
    let setting = get_library_settings(store.connection(), media_root, availability)?;
    Ok(setting
        .and_then(|row| row.text("password_hash").map(str::to_owned))
        .filter(|hash| !hash.is_empty()))
}

/// `GET /api/categories` (`main.py:825`).
///
/// # Errors
///
/// A storage failure, or a missing database handle.
pub fn categories(state: &Catalog) -> Result<Value, Failure> {
    let db = state.require_db()?;
    let rows = query_or_500(db.with(|store| get_categories(store.connection())))?;
    Ok(Value::Array(
        rows.into_iter().map(|row| row.to_value()).collect(),
    ))
}

/// `GET /api/review-queue` (`main.py:872`).
///
/// The special-episode filter is DIFF-019 and lives in `mt-store`, so this handler
/// is a straight call — the point being that a reviewer sees no filter here and
/// finds it in the query layer instead.
///
/// # Errors
///
/// A 422 for an uncoercible `limit`/`offset`, a storage failure, or a missing
/// database handle.
pub fn review_queue(state: &Catalog, raw_query: Option<&str>) -> Result<Value, Failure> {
    // Signature order: limit, offset. Python declares them without `Query(...)`
    // (`async def api_review_queue(limit: int = 50, offset: int = 0)`), and
    // FastAPI still treats a non-`Query` scalar in a GET handler as a query
    // parameter, so a bad value is a 422 rather than a 500.
    let mut params = Params::new(raw_query);
    let limit = params.int("limit", 50);
    let offset = params.int("offset", 0);
    params.finish(())?;

    let db = state.require_db()?;
    let queue = query_or_500(db.with(|store| get_review_queue(store.connection(), limit, offset)))?;
    Ok(queue.to_value())
}

/// `_require_enabled_media_root` (`main.py:153`).
///
/// Three rejections, in Python's order: empty → `400 media_root required`; unknown
/// root → `404 media_root not found`; `enabled = 0` → `400 media_root disabled`.
///
/// Shared with the write half ([`crate::writes`]) because five of the sixteen write
/// routes validate a root the same way, and duplicating the three detail strings would
/// be the easiest place for them to drift.
pub fn require_enabled_media_root(state: &Catalog, media_root: &str) -> Result<String, Failure> {
    if media_root.is_empty() {
        return Err(Failure::text(400, "media_root required"));
    }
    let known = &state.library_roots;
    let canonical = crate::config::canonical_media_root(media_root, known, &state.cwd);
    if !known.is_empty() && canonical.is_none() {
        tracing::warn!(
            media_root,
            "media_root validation failed: unknown media_root; the configured libraries are {:?}",
            known
        );
        return Err(Failure::text(404, "media_root not found"));
    }
    let effective = canonical.unwrap_or_else(|| media_root.to_owned());
    let db = state.require_db()?;
    let setting = query_or_500(
        db.with(|store| get_library_settings(store.connection(), &effective, &state.scrapers)),
    )?;
    if let Some(setting) = setting {
        if setting.integer("enabled").unwrap_or(1) == 0 {
            tracing::warn!(
                library = effective.as_str(),
                "media_root validation failed: disabled media_root"
            );
            return Err(Failure::text(400, "media_root disabled"));
        }
    }
    Ok(effective)
}

/// `{"movies": [], "total": 0}`, the body of an empty page.
#[must_use]
pub fn empty_page() -> Value {
    Value::object([
        ("movies", Value::Array(Vec::new())),
        ("total", Value::Int(0)),
    ])
}

/// Answers a handler result with the right status and body.
#[must_use]
pub fn respond(result: Result<Value, Failure>) -> axum::response::Response {
    match result {
        Ok(value) => crate::http::json_response(&value),
        Err(failure) => axum::response::IntoResponse::into_response(failure),
    }
}

fn ok_true() -> Value {
    Value::object([("ok", Value::Bool(true))])
}

fn string_array(items: &[String]) -> Value {
    Value::Array(
        items
            .iter()
            .map(|item| Value::String(item.clone()))
            .collect(),
    )
}

/// Python's `Path(root).name or root`.
fn display_name(root: &str) -> String {
    std::path::Path::new(root)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| root.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_page_shape() {
        let page = empty_page();
        assert_eq!(
            crate::http::compact_json(&page),
            "{\"movies\":[],\"total\":0}"
        );
    }

    #[test]
    fn display_name_matches_python_path_name() {
        assert_eq!(display_name("/media/library"), "library");
        assert_eq!(display_name("/media/library/"), "library");
        assert_eq!(display_name("fixtures/media"), "media");
    }

    #[test]
    fn no_database_means_the_frozen_500() {
        let state = Catalog::empty();
        let failure = setup_status(&state).expect_err("no db");
        assert_eq!(
            failure.status(),
            axum::http::StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(
            crate::http::compact_error(&failure.envelope()),
            "{\"detail\":\"Internal Server Error\"}"
        );
    }

    #[test]
    fn empty_query_short_circuits_before_the_database() {
        // No database handle at all: without the short-circuit this would be a
        // 500 rather than the empty page.
        let state = Catalog::empty();
        let page = search(&state, Some("q=")).expect("empty q is a 200");
        assert_eq!(
            crate::http::compact_json(&page),
            "{\"movies\":[],\"total\":0}"
        );
    }

    #[test]
    fn folder_required_comes_before_the_media_root_check() {
        let state = Catalog::empty();
        match folder_specials(&state, Some("media_root=/media/library")) {
            Err(Failure::Text { status, detail }) => {
                assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);
                assert_eq!(detail, "folder required");
            }
            other => panic!("expected 400 folder required, got {other:?}"),
        }
    }

    #[test]
    fn media_root_required_comes_before_the_database() {
        let state = Catalog::empty();
        match folder_specials(&state, Some("folder=Show")) {
            Err(Failure::Text { status, detail }) => {
                assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);
                assert_eq!(detail, "media_root required");
            }
            other => panic!("expected 400 media_root required, got {other:?}"),
        }
    }

    #[test]
    fn bad_bool_is_a_422_not_a_400() {
        let state = Catalog::empty();
        match folder_specials(
            &state,
            Some("folder=Show&media_root=/media/library&include_movies=zzz"),
        ) {
            Err(Failure::Validation(entries)) => {
                assert_eq!(entries[0].kind, "bool_parsing");
                assert_eq!(entries[0].loc, ["query", "include_movies"]);
            }
            other => panic!("expected a 422, got {other:?}"),
        }
    }

    #[test]
    fn missing_media_root_is_a_bare_400() {
        let state = Catalog::empty();
        match library_verify(&state, b"{}") {
            Err(failure) => {
                assert_eq!(failure.status(), axum::http::StatusCode::BAD_REQUEST);
                assert_eq!(
                    crate::http::compact_error(&failure.envelope()),
                    "{\"detail\":\"Bad Request\"}"
                );
            }
            other => panic!("expected 400 Bad Request, got {other:?}"),
        }
    }
}
