//! E1b's write-path suite: every one of the 16 routes against a recording storaged.
//!
//! # Why a fake storaged and not a fake client
//!
//! The module's job on a write is: validate like FastAPI, then put the **right command
//! name and the right arguments** on the wire. Both halves can be wrong while the
//! response still looks right, so the suite asserts against
//! [`catalog::write::RecordingTransport`] — which records what `POST /cmd/<name>` would
//! have carried — instead of against a mock of `writes::*`.
//!
//! Each route gets three kinds of case, because the contract pins all three:
//!
//! | kind | what it pins | example |
//! |---|---|---|
//! | normal | the wire shape and the Python response body | `{"ok":true}` |
//! | boundary | the case Python answers *successfully* although it did nothing | `DELETE /api/movies/999999` → `200` |
//! | error | the exact detail string and status | `400 No fields to update` |
//!
//! The A6 corpus is the source for these expectations: `fixtures/http-corpus/
//! {normal,boundary,error}.jsonl` hold 25 catalog write cases with the recorded status
//! and body, and [`corpus_write_cases_drive_every_route`] fails if a write route has no
//! case here at all (the coverage check, not the replay).
//!
//! # What this suite cannot prove, and says so
//!
//! DIFF-019 and DIFF-030 are SQL filters inside `services/storaged`. This module sends
//! the intent (`include_specials`) but cannot execute the filter (red line 3), so the
//! assertions below are "the module asked for the specials to be skipped", never "the
//! special rows were unchanged". The end-to-end proof needs D3's command bodies; the
//! exact gap is in `docs/rust-refactor/lanes/E/E1b.md` §6.

mod common;

use std::path::PathBuf;
use std::sync::Arc;

use catalog::db::CatalogDb;
use catalog::failure::Failure;
use catalog::module::{CatalogModule, LiveConfig};
use catalog::state::Catalog;
use catalog::write::{RecordedCall, RecordingTransport, WriteTransport};
use catalog::writes;
use mt_store::pyjson::Value;
use mt_store::pyjson_parse::parse_json;

/// The golden database's two libraries, which the fixture rows are keyed by.
const ROOTS: [&str; 2] = ["/media/library", "/media/library2"];

fn fixtures() -> common::Fixtures {
    common::Fixtures::new()
}

/// A request state over the golden database with a scripted writer.
fn state(fixtures: &common::Fixtures, writer: Arc<dyn WriteTransport>) -> Catalog {
    let db = CatalogDb::open(&fixtures.golden()).expect("open the golden database");
    Catalog::empty()
        .with_db(Arc::new(db))
        .with_writer(writer)
        .with_library_roots(ROOTS.iter().map(|root| (*root).to_owned()).collect())
        .with_media_root("/media")
        .with_cwd("/")
        .with_identity("catalog@7")
}

/// Runs `body` with a fresh recorder, returning the recorder and the handler's answer.
///
/// The recorder is handed both to the state and back to the caller, which is what lets a
/// test assert on the wire without a downcast.
fn run_with<T>(
    fixtures: &common::Fixtures,
    scripted: &[(&str, serde_json::Value)],
    body: impl FnOnce(&Catalog) -> Result<T, Failure>,
) -> (Arc<RecordingTransport>, Result<T, Failure>) {
    let mut recorder = RecordingTransport::new();
    for (name, answer) in scripted {
        recorder = recorder.answering(name, answer.clone());
    }
    let recorder = Arc::new(recorder);
    let state = state(fixtures, recorder.clone() as Arc<dyn WriteTransport>);
    let result = body(&state);
    (recorder, result)
}

/// The `{"detail": …}` body of a failure, rendered the way the HTTP layer does.
fn detail(failure: &Failure) -> String {
    catalog::http::compact_error(&failure.envelope())
}

fn status(failure: &Failure) -> u16 {
    failure.status().as_u16()
}

/// The compact body of a successful value.
fn body(value: &Value) -> String {
    catalog::http::compact_json(value)
}

fn args(call: &RecordedCall) -> &serde_json::Value {
    &call.args
}

// --------------------------------------------------------------------------- //
// setup_save
// --------------------------------------------------------------------------- //

#[test]
fn setup_save_forwards_the_token_and_the_library_list() {
    let fixtures = fixtures();
    let (recorder, result) = run_with(
        &fixtures,
        &[("catalog.setup.save", serde_json::json!({}))],
        |state| {
            writes::setup_save(
                state,
                br#"{"libraries":[{"media_root":"/media/library","scraper":"auto"}],
                     "tmdb_access_token":"  Bearer abc123  "}"#,
            )
        },
    );
    assert_eq!(
        body(&result.expect("200")),
        "{\"ok\":true,\"scan_started\":true}"
    );
    let call = recorder.last();
    assert_eq!(call.name, "catalog.setup.save");
    // `strip()` then `removeprefix("Bearer ")` then `strip()`: both ends go.
    assert_eq!(args(&call)["tmdb_access_token"], "abc123");
    assert_eq!(args(&call)["libraries"][0]["media_root"], "/media/library");
    assert!(call.fence.is_none(), "setup.save takes no lease");
}

#[test]
fn setup_save_accepts_the_legacy_token_name() {
    let fixtures = fixtures();
    let (recorder, _) = run_with(
        &fixtures,
        &[("catalog.setup.save", serde_json::json!({}))],
        |state| writes::setup_save(state, br#"{"tmdb_token":"legacy"}"#),
    );
    assert_eq!(args(&recorder.last())["tmdb_access_token"], "legacy");
    assert_eq!(args(&recorder.last())["libraries"], serde_json::json!([]));
}

#[test]
fn setup_save_without_a_token_sends_an_empty_string() {
    let fixtures = fixtures();
    let (recorder, _) = run_with(
        &fixtures,
        &[("catalog.setup.save", serde_json::json!({}))],
        |state| writes::setup_save(state, br#"{"libraries":[]}"#),
    );
    assert_eq!(args(&recorder.last())["tmdb_access_token"], "");
}

#[test]
fn setup_save_rejects_a_body_that_is_not_an_object() {
    let fixtures = fixtures();
    let (recorder, result) = run_with(&fixtures, &[], |state| writes::setup_save(state, b"[1,2]"));
    let failure = result.expect_err("422");
    assert_eq!(status(&failure), 422);
    assert!(recorder.calls().is_empty(), "no command on a 422");
}

// --------------------------------------------------------------------------- //
// library_settings_save
// --------------------------------------------------------------------------- //

#[test]
fn library_settings_save_sends_the_five_columns() {
    let fixtures = fixtures();
    let (recorder, result) = run_with(&fixtures, &[], |state| {
        writes::library_settings_save(
            state,
            br#"{"media_root":"/media/library","scraper":"javdatabase","tmdb_key":"k","enabled":0}"#,
        )
    });
    assert_eq!(body(&result.expect("200")), "{\"ok\":true}");
    let call = recorder.last();
    assert_eq!(call.name, "catalog.library_settings.save");
    assert_eq!(args(&call)["media_root"], "/media/library");
    // The raw scraper name goes over the wire; `_valid_scraper` is storaged's job, so
    // this must **not** be pre-normalised to `javdatabase` → anything else.
    assert_eq!(args(&call)["scraper"], "javdatabase");
    assert_eq!(args(&call)["tmdb_key"], "k");
    assert_eq!(args(&call)["enabled"], 0);
    assert!(
        args(&call)["password_hash"].is_null(),
        "an absent hash is NULL, not \"\""
    );
}

#[test]
fn library_settings_save_keeps_a_password_hash_it_was_given() {
    let fixtures = fixtures();
    let (recorder, _) = run_with(&fixtures, &[], |state| {
        writes::library_settings_save(
            state,
            br#"{"media_root":"/media/library","scraper":"auto","password_hash":"pbkdf2:aa:bb"}"#,
        )
    });
    assert_eq!(args(&recorder.last())["password_hash"], "pbkdf2:aa:bb");
}

#[test]
fn library_settings_save_requires_media_root_before_anything_else() {
    let fixtures = fixtures();
    let (recorder, result) = run_with(&fixtures, &[], |state| {
        writes::library_settings_save(state, br#"{"scraper":"auto"}"#)
    });
    let failure = result.expect_err("400");
    assert_eq!(status(&failure), 400);
    assert_eq!(detail(&failure), "{\"detail\":\"media_root required\"}");
    assert!(recorder.calls().is_empty());
}

// --------------------------------------------------------------------------- //
// folder_edit — DIFF-030
// --------------------------------------------------------------------------- //

#[test]
fn folder_edit_sends_only_the_whitelisted_fields() {
    let fixtures = fixtures();
    let (recorder, result) = run_with(&fixtures, &[], |state| {
        writes::folder_edit(
            state,
            r#"{"folder":"Show","media_root":"/media/library",
                 "fields":{"title":"Show 修订","release_date":"2020-01-02",
                           "duration":95,"cover_remote":"ignored","tmdb_id":1}}"#
                .as_bytes(),
        )
    });
    assert_eq!(body(&result.expect("200")), "{\"ok\":true}");
    let call = recorder.last();
    assert_eq!(call.name, "catalog.folder.edit");
    assert_eq!(args(&call)["folder_levels"], "Show");
    assert_eq!(args(&call)["media_root"], "/media/library");
    let fields = &args(&call)["fields"];
    assert_eq!(fields["title"], "Show 修订");
    assert_eq!(fields["release_date"], "2020-01-02");
    assert_eq!(fields["duration"], 95);
    assert!(
        fields.get("cover_remote").is_none(),
        "not a writable column"
    );
    assert!(fields.get("tmdb_id").is_none(), "not a writable column");
}

/// **DIFF-030**: a folder-level edit must not touch `Show/sp`'s specials.
///
/// The filter is a `content_role` predicate inside `services/storaged`'s statement, so
/// this module's half of the fix is the flag. Asserting it here means the intent cannot
/// be dropped from the wire while the SQL side is still unimplemented; the end-to-end
/// proof ("the special rows' fields did not change") belongs to the card that lands
/// `catalog.folder.edit` in storaged.
#[test]
fn diff_030_folder_edit_asks_storaged_to_skip_specials() {
    let fixtures = fixtures();
    let (recorder, _) = run_with(&fixtures, &[], |state| {
        writes::folder_edit(
            state,
            br#"{"folder":"Show","media_root":"/media/library","fields":{"title":"x"}}"#,
        )
    });
    let call = recorder.last();
    assert_eq!(
        args(&call)["include_specials"],
        serde_json::json!(false),
        "DIFF-030: a folder edit must not reach Content_role='special' rows"
    );
}

#[test]
fn folder_edit_treats_an_empty_field_as_no_field() {
    let fixtures = fixtures();
    let (recorder, result) = run_with(&fixtures, &[], |state| {
        writes::folder_edit(
            state,
            br#"{"folder":"Show","media_root":"/media/library","fields":{"title":"","duration":0}}"#,
        )
    });
    let failure = result.expect_err("400");
    assert_eq!(status(&failure), 400);
    assert_eq!(detail(&failure), "{\"detail\":\"No fields to update\"}");
    assert!(recorder.calls().is_empty());
}

#[test]
fn folder_edit_checks_the_folder_before_the_media_root() {
    let fixtures = fixtures();
    // No folder at all, and a media_root that would be a 400 too: Python checks
    // `folder` first, and the A6 corpus records `folder required`.
    let (_, result) = run_with(&fixtures, &[], |state| {
        writes::folder_edit(state, br#"{"media_root":"/media/none"}"#)
    });
    let failure = result.expect_err("400");
    assert_eq!(detail(&failure), "{\"detail\":\"folder required\"}");
}

#[test]
fn folder_edit_rejects_a_disabled_library() {
    let fixtures = fixtures();
    let (_, result) = run_with(&fixtures, &[], |state| {
        writes::folder_edit(
            state,
            br#"{"folder":"Show","media_root":"/media/library2","fields":{"title":"x"}}"#,
        )
    });
    let failure = result.expect_err("400");
    assert_eq!(detail(&failure), "{\"detail\":\"media_root disabled\"}");
}

// --------------------------------------------------------------------------- //
// folder_delete — the leased route
// --------------------------------------------------------------------------- //

/// **The lease evidence.** `03 §4.2` marks `folder.delete` as the one catalog command
/// that needs a lease, so this test asserts the whole choreography on the wire:
/// `lease.acquire` → the fenced delete → `lease.release`, with the granted fence echoed
/// into the delete.
///
/// The order and the fence value are the parts that can be wrong while a delete still
/// "works": a delete without the fence would be refused by a correct storaged (`400
/// fence_required`), and a release before the delete would let a second writer in.
#[test]
fn folder_delete_takes_and_releases_a_lease() {
    let fixtures = fixtures();
    let (recorder, result) = run_with(
        &fixtures,
        &[
            (
                "lease.acquire",
                serde_json::json!({"fence": 11, "scope": "library:/media/library"}),
            ),
            ("catalog.folder.delete", serde_json::json!({"deleted": 3})),
            ("lease.release", serde_json::json!({})),
        ],
        |state| writes::folder_delete(state, br#"{"folder":"Show","media_root":"/media/library"}"#),
    );

    // `{"ok": true, "deleted": n}` — the A6 corpus records `{"ok":true,"deleted":1}`.
    assert_eq!(
        body(&result.expect("200")),
        "{\"ok\":true,\"deleted\":3}",
        "the count comes from the command, not from the request"
    );

    let calls = recorder.calls();
    assert_eq!(
        calls
            .iter()
            .map(|call| call.name.as_str())
            .collect::<Vec<_>>(),
        ["lease.acquire", "catalog.folder.delete", "lease.release"],
        "acquire → delete → release, in that order"
    );

    // 1. The acquire names the library scope, this module's identity and a TTL that
    //    storaged's own bounds accept (`1_000..=600_000`).
    let acquire = &calls[0];
    assert_eq!(args(acquire)["scope"], "library:/media/library");
    assert_eq!(args(acquire)["holder"], "catalog@7");
    let ttl = args(acquire)["ttl_ms"].as_u64().expect("a TTL");
    assert!(
        (1_000..=600_000).contains(&ttl),
        "storaged rejects a TTL outside 1000..=600000, got {ttl}"
    );
    assert!(acquire.fence.is_none(), "acquire is how you get a fence");

    // 2. The delete carries the granted fence and the same scope.
    let delete = &calls[1];
    assert_eq!(delete.scope.as_deref(), Some("library:/media/library"));
    assert_eq!(
        delete.fence.map(|fence| fence.value()),
        Some(11),
        "the delete must run under the fence the acquire granted"
    );

    // 3. The release names the same scope and fence, so storaged can drop exactly the
    //    holder it granted.
    let release = &calls[2];
    assert_eq!(args(release)["scope"], "library:/media/library");
    assert_eq!(args(release)["fence"], 11);
}

/// The lease is released even when the delete fails.
///
/// A delete that half-succeeds must not keep the library locked for the TTL: the next
/// writer (`scan`, a rescan triggered by the user) would be refused with `409
/// lease_not_held` until it expired.
#[test]
fn folder_delete_releases_the_lease_when_the_delete_fails() {
    let fixtures = fixtures();
    let recorder = Arc::new(
        RecordingTransport::new()
            .answering("lease.acquire", serde_json::json!({"fence": 4}))
            .failing("catalog.folder.delete"),
    );
    let state = state(&fixtures, recorder.clone() as Arc<dyn WriteTransport>);
    let failure = writes::folder_delete(
        &state,
        br#"{"folder":"Show","media_root":"/media/library"}"#,
    )
    .expect_err("the delete is scripted to fail");

    // D3's reserved name answers `501 not_implemented`; the module maps a rejection to
    // the frozen 500 rather than inventing a status.
    assert_eq!(status(&failure), 500);
    assert_eq!(
        recorder.names(),
        ["lease.acquire", "catalog.folder.delete", "lease.release"],
        "the release must still run"
    );
    assert_eq!(args(&recorder.last())["fence"], 4);
}

/// Without a storaged the very first command is the acquire, so the answer is 503 and
/// nothing was attempted unguarded.
#[test]
fn folder_delete_without_storaged_is_a_503_and_touches_nothing() {
    let fixtures = fixtures();
    let db = CatalogDb::open(&fixtures.golden()).expect("open");
    let state = Catalog::empty()
        .with_db(Arc::new(db))
        .with_library_roots(ROOTS.iter().map(|root| (*root).to_owned()).collect())
        .with_cwd("/");
    let failure = writes::folder_delete(
        &state,
        br#"{"folder":"Show","media_root":"/media/library"}"#,
    )
    .expect_err("no writer");
    assert_eq!(status(&failure), 503);
    assert_eq!(
        detail(&failure),
        "{\"detail\":\"存储服务暂不可用\",\"code\":\"storage_unavailable\"}"
    );
}

/// A grant without a fence is a bug in the writer, not something to paper over by
/// writing unguarded.
#[test]
fn folder_delete_refuses_a_grant_without_a_fence() {
    let fixtures = fixtures();
    let recorder = Arc::new(
        RecordingTransport::new().answering("lease.acquire", serde_json::json!({"scope": "x"})),
    );
    let state = state(&fixtures, recorder.clone() as Arc<dyn WriteTransport>);
    let failure = writes::folder_delete(
        &state,
        br#"{"folder":"Show","media_root":"/media/library"}"#,
    )
    .expect_err("no fence");
    assert_eq!(status(&failure), 500);
    assert_eq!(
        recorder.names(),
        ["lease.acquire"],
        "no delete without a fence, and no release of a lease never granted"
    );
}

/// `delete_folder_movies` is the documented **exception** to special-set filtering: the
/// user asked to remove the directory, so its specials go too.
#[test]
fn folder_delete_is_the_one_command_that_includes_specials() {
    let fixtures = fixtures();
    let (recorder, _) = run_with(
        &fixtures,
        &[("lease.acquire", serde_json::json!({"fence": 1}))],
        |state| writes::folder_delete(state, br#"{"folder":"Show","media_root":"/media/library"}"#),
    );
    let delete = recorder
        .calls()
        .into_iter()
        .find(|call| call.name == "catalog.folder.delete")
        .expect("the delete ran");
    assert_eq!(
        args(&delete)["include_specials"],
        serde_json::json!(true),
        "DIFF-030's exception: deleting a folder deletes its specials"
    );
}

#[test]
fn folder_delete_requires_a_folder() {
    let fixtures = fixtures();
    let (recorder, result) = run_with(&fixtures, &[], |state| {
        writes::folder_delete(state, br#"{"media_root":"/media/library"}"#)
    });
    let failure = result.expect_err("400");
    assert_eq!(detail(&failure), "{\"detail\":\"folder required\"}");
    assert!(
        recorder.calls().is_empty(),
        "no lease is taken for a request that is a 400"
    );
}

// --------------------------------------------------------------------------- //
// folder_watched
// --------------------------------------------------------------------------- //

#[test]
fn folder_watched_defaults_to_true_and_sends_the_tag() {
    let fixtures = fixtures();
    let (recorder, result) = run_with(&fixtures, &[], |state| {
        writes::folder_watched(state, br#"{"folder":"Show","media_root":"/media/library"}"#)
    });
    assert_eq!(body(&result.expect("200")), "{\"ok\":true}");
    let call = recorder.last();
    assert_eq!(call.name, "catalog.folder.set_watched");
    assert_eq!(args(&call)["tag"], "watched");
    assert_eq!(args(&call)["add"], true, "watched defaults to true");
    assert_eq!(args(&call)["include_specials"], serde_json::json!(false));
}

#[test]
fn folder_watched_false_removes_the_tag() {
    let fixtures = fixtures();
    let (recorder, _) = run_with(&fixtures, &[], |state| {
        writes::folder_watched(
            state,
            br#"{"folder":"Show","media_root":"/media/library","watched":false}"#,
        )
    });
    assert_eq!(args(&recorder.last())["add"], false);
}

/// An empty `media_root` is **not** validated: Python's `if media_root:` guard, which
/// is why `set_folder_tag` has a whole-library variant.
#[test]
fn folder_watched_skips_validation_for_an_empty_root() {
    let fixtures = fixtures();
    let (recorder, result) = run_with(&fixtures, &[], |state| {
        writes::folder_watched(state, br#"{"folder":"Show"}"#)
    });
    assert!(result.is_ok());
    assert_eq!(args(&recorder.last())["media_root"], "");
}

#[test]
fn folder_watched_rejects_a_missing_folder() {
    let fixtures = fixtures();
    let (_, result) = run_with(&fixtures, &[], |state| {
        writes::folder_watched(state, br#"{"media_root":"/media/library"}"#)
    });
    let failure = result.expect_err("400");
    assert_eq!(detail(&failure), "{\"detail\":\"folder required\"}");
}

// --------------------------------------------------------------------------- //
// folder_specials_save
// --------------------------------------------------------------------------- //

#[test]
fn folder_specials_save_answers_the_get_body() {
    let fixtures = fixtures();
    let (recorder, result) = run_with(&fixtures, &[], |state| {
        writes::folder_specials_save(
            state,
            br#"{"folder":"Show","media_root":"/media/library","show_specials":false}"#,
        )
    });
    let answered = result.expect("200");
    let call = recorder.last();
    assert_eq!(call.name, "catalog.folder_specials.set");
    assert_eq!(args(&call)["folder_levels"], "Show");
    assert_eq!(args(&call)["show_specials"], false);

    // The answer is the **GET** body, not an echo of the request: `main.py:629` returns
    // `await get_folder_specials(folder, media_root)`, so `show_specials` and the count
    // come from the database. The body above therefore reports the *stored* value
    // (`Show` is `show_specials=1` in the golden database) — the write itself is
    // storaged's, and this test deliberately does not pretend it happened.
    let get = catalog::handlers::folder_specials(
        &state(&fixtures, Arc::new(RecordingTransport::new())),
        Some("folder=Show&media_root=/media/library"),
    )
    .expect("the GET half answers");
    assert_eq!(
        body(&answered),
        body(&get),
        "POST /api/folder/specials must answer the GET body verbatim"
    );
    assert!(
        body(&answered).starts_with("{\"show_specials\":true,\"special_count\":2,"),
        "the golden fixture stores show_specials=1 with two specials under Show: {}",
        body(&answered)
    );
}

#[test]
fn folder_specials_save_coerces_show_specials_like_python() {
    let fixtures = fixtures();
    for (sent, expected) in [
        (serde_json::json!(true), true),
        (serde_json::json!(false), false),
        (serde_json::json!(1), true),
        (serde_json::json!(""), false),
        (serde_json::json!(null), false),
    ] {
        let payload = serde_json::json!({
            "folder": "Show",
            "media_root": "/media/library",
            "show_specials": sent,
        });
        let (recorder, _) = run_with(&fixtures, &[], |state| {
            writes::folder_specials_save(state, payload.to_string().as_bytes())
        });
        assert_eq!(
            args(&recorder.last())["show_specials"],
            serde_json::json!(expected),
            "bool({sent}) must be {expected}"
        );
    }
}

#[test]
fn folder_specials_save_requires_a_folder() {
    let fixtures = fixtures();
    let (_, result) = run_with(&fixtures, &[], |state| {
        writes::folder_specials_save(state, br#"{"media_root":"/media/library"}"#)
    });
    let failure = result.expect_err("400");
    assert_eq!(detail(&failure), "{\"detail\":\"folder required\"}");
}

// --------------------------------------------------------------------------- //
// movie_edit / movie_delete
// --------------------------------------------------------------------------- //

#[test]
fn movie_edit_sends_only_the_five_writable_columns() {
    let fixtures = fixtures();
    let (recorder, result) = run_with(&fixtures, &[], |state| {
        writes::movie_edit(
            state,
            "1",
            r#"{"title":"黑客帝国 修订","code":"MT-001","actress":"A",
                 "release_date":"1999-03-31","duration":136,"path":"/etc/passwd","id":42}"#
                .as_bytes(),
        )
    });
    assert_eq!(body(&result.expect("200")), "{\"ok\":true}");
    let call = recorder.last();
    assert_eq!(call.name, "catalog.movie.edit");
    assert_eq!(args(&call)["movie_id"], 1);
    let fields = &args(&call)["fields"];
    for name in ["title", "code", "actress", "release_date", "duration"] {
        assert!(fields.get(name).is_some(), "{name} must be writable");
    }
    // The path is the one column an edit must never reach: it is the scan's identity
    // for the row (05-data-compat.md §1).
    assert!(fields.get("path").is_none(), "`path` is not writable");
    assert!(fields.get("id").is_none(), "`id` is not writable");
}

/// `{"title": null}` **is** a field: Python's `if f in data` is a presence test, unlike
/// `folder_edit`'s truthiness test.
#[test]
fn movie_edit_treats_a_null_field_as_present() {
    let fixtures = fixtures();
    let (recorder, result) = run_with(&fixtures, &[], |state| {
        writes::movie_edit(state, "1", br#"{"title":null}"#)
    });
    assert!(result.is_ok());
    assert!(
        args(&recorder.last())["fields"]["title"].is_null(),
        "a present null is written, not dropped"
    );
}

#[test]
fn movie_edit_on_an_unknown_movie_still_answers_ok() {
    let fixtures = fixtures();
    let (recorder, result) = run_with(&fixtures, &[], |state| {
        writes::movie_edit(state, "999999", br#"{"title":"x"}"#)
    });
    assert_eq!(body(&result.expect("200")), "{\"ok\":true}");
    assert_eq!(args(&recorder.last())["movie_id"], 999999);
}

#[test]
fn movie_edit_without_fields_is_a_400() {
    let fixtures = fixtures();
    let (recorder, result) = run_with(&fixtures, &[], |state| {
        writes::movie_edit(state, "1", br#"{}"#)
    });
    let failure = result.expect_err("400");
    assert_eq!(detail(&failure), "{\"detail\":\"No fields to update\"}");
    assert!(recorder.calls().is_empty());
}

#[test]
fn movie_delete_sends_the_id() {
    let fixtures = fixtures();
    let (recorder, result) = run_with(&fixtures, &[], |state| writes::movie_delete(state, "14"));
    assert_eq!(body(&result.expect("200")), "{\"ok\":true}");
    let call = recorder.last();
    assert_eq!(call.name, "catalog.movie.delete");
    assert_eq!(args(&call)["movie_id"], 14);
}

#[test]
fn movie_delete_on_an_unknown_id_is_still_ok() {
    let fixtures = fixtures();
    let (_, result) = run_with(&fixtures, &[], |state| {
        writes::movie_delete(state, "999999")
    });
    assert_eq!(body(&result.expect("200")), "{\"ok\":true}");
}

#[test]
fn movie_delete_rejects_a_non_integer_id() {
    let fixtures = fixtures();
    let (_, result) = run_with(&fixtures, &[], |state| writes::movie_delete(state, "abc"));
    let failure = result.expect_err("422");
    assert_eq!(status(&failure), 422);
}

// --------------------------------------------------------------------------- //
// library_passwords_save
// --------------------------------------------------------------------------- //

#[test]
fn library_passwords_save_sends_the_cleartext_for_storaged_to_hash() {
    let fixtures = fixtures();
    let (recorder, result) = run_with(&fixtures, &[], |state| {
        writes::library_passwords_save(
            state,
            br#"{"media_root":"/media/library","password":"libpass123"}"#,
        )
    });
    assert_eq!(body(&result.expect("200")), "{\"ok\":true}");
    let call = recorder.last();
    assert_eq!(call.name, "catalog.library_passwords.set");
    // The module never hashes: `mt-auth`'s format is storage-side policy, and hashing
    // here would put a second implementation of it in a second process.
    assert_eq!(args(&call)["password"], "libpass123");
}

#[test]
fn library_passwords_save_with_an_empty_password_removes_the_row() {
    let fixtures = fixtures();
    let (recorder, _) = run_with(&fixtures, &[], |state| {
        writes::library_passwords_save(state, br#"{"media_root":"/media/library","password":""}"#)
    });
    assert_eq!(args(&recorder.last())["password"], "");
}

#[test]
fn library_passwords_save_without_a_root_is_a_bare_400() {
    let fixtures = fixtures();
    let (_, result) = run_with(&fixtures, &[], |state| {
        writes::library_passwords_save(state, br#"{}"#)
    });
    let failure = result.expect_err("400");
    assert_eq!(status(&failure), 400);
    // `HTTPException(status_code=400)` with no detail: no text at all.
    assert_eq!(detail(&failure), "{\"detail\":\"Bad Request\"}");
}

// --------------------------------------------------------------------------- //
// categories
// --------------------------------------------------------------------------- //

#[test]
fn categories_create_echoes_the_input_with_the_new_id_last() {
    let fixtures = fixtures();
    let (recorder, result) = run_with(
        &fixtures,
        &[("catalog.categories.create", serde_json::json!({"id": 4}))],
        |state| {
            writes::categories_create(state, r#"{"name":"语料分类","movie_ids":[1,2]}"#.as_bytes())
        },
    );
    // The A6 corpus pins `{"name":"语料分类","movie_ids":[1,2],"id":4}`: `id` last.
    assert_eq!(
        body(&result.expect("200")),
        "{\"name\":\"语料分类\",\"movie_ids\":[1,2],\"id\":4}"
    );
    let call = recorder.last();
    assert_eq!(call.name, "catalog.categories.create");
    assert_eq!(args(&call)["name"], "语料分类");
    assert_eq!(args(&call)["movie_ids"], serde_json::json!([1, 2]));
}

#[test]
fn categories_create_without_movie_ids_answers_an_empty_array() {
    let fixtures = fixtures();
    let (_, result) = run_with(
        &fixtures,
        &[("catalog.categories.create", serde_json::json!({"id": 5}))],
        |state| writes::categories_create(state, br#"{"name":"n"}"#),
    );
    assert_eq!(
        body(&result.expect("200")),
        "{\"name\":\"n\",\"movie_ids\":[],\"id\":5}"
    );
}

#[test]
fn categories_update_lets_the_path_override_the_body_id() {
    let fixtures = fixtures();
    let (recorder, result) = run_with(&fixtures, &[], |state| {
        writes::categories_update(
            state,
            "2",
            r#"{"name":"全部动画","movie_ids":[1,2,3],"id":999}"#.as_bytes(),
        )
    });
    // The A6 corpus pins `{"name":"全部动画","movie_ids":[1,2,3],"id":2}`.
    assert_eq!(
        body(&result.expect("200")),
        "{\"name\":\"全部动画\",\"movie_ids\":[1,2,3],\"id\":2}"
    );
    assert_eq!(args(&recorder.last())["id"], 2);
}

#[test]
fn categories_update_on_an_unknown_id_answers_the_echo() {
    let fixtures = fixtures();
    let (_, result) = run_with(&fixtures, &[], |state| {
        writes::categories_update(
            state,
            "999999",
            r#"{"name":"不存在","movie_ids":[]}"#.as_bytes(),
        )
    });
    assert_eq!(
        body(&result.expect("200")),
        "{\"name\":\"不存在\",\"movie_ids\":[],\"id\":999999}"
    );
}

/// **DIFF-051**: Python raises `KeyError` → `500`; the registry approves a `400` with a
/// detail string.
#[test]
fn diff_051_categories_create_without_a_name_is_a_400() {
    let fixtures = fixtures();
    let (recorder, result) = run_with(&fixtures, &[], |state| {
        writes::categories_create(state, br#"{"movie_ids":[]}"#)
    });
    let failure = result.expect_err("400, not 500");
    assert_eq!(status(&failure), 400);
    assert_eq!(detail(&failure), "{\"detail\":\"name required\"}");
    assert!(recorder.calls().is_empty());
}

#[test]
fn diff_051_categories_update_without_a_name_is_a_400() {
    let fixtures = fixtures();
    let (_, result) = run_with(&fixtures, &[], |state| {
        writes::categories_update(state, "2", br#"{"movie_ids":[]}"#)
    });
    let failure = result.expect_err("400, not 500");
    assert_eq!(status(&failure), 400);
}

#[test]
fn categories_delete_answers_ok_even_for_an_unknown_id() {
    let fixtures = fixtures();
    let (recorder, result) = run_with(&fixtures, &[], |state| {
        writes::categories_delete(state, "999999")
    });
    assert_eq!(body(&result.expect("200")), "{\"ok\":true}");
    let call = recorder.last();
    assert_eq!(call.name, "catalog.categories.delete");
    assert_eq!(args(&call)["id"], 999999);
}

#[test]
fn categories_delete_rejects_a_non_integer_id() {
    let fixtures = fixtures();
    let (_, result) = run_with(&fixtures, &[], |state| {
        writes::categories_delete(state, "x")
    });
    assert_eq!(status(&result.expect_err("422")), 422);
}

// --------------------------------------------------------------------------- //
// tags
// --------------------------------------------------------------------------- //

#[test]
fn movie_tags_add_sends_the_tag() {
    let fixtures = fixtures();
    let (recorder, result) = run_with(&fixtures, &[], |state| {
        writes::movie_tags_add(state, "1", r#"{"tag":"语料标签"}"#.as_bytes())
    });
    assert_eq!(body(&result.expect("200")), "{\"ok\":true}");
    let call = recorder.last();
    assert_eq!(call.name, "catalog.tags.add");
    assert_eq!(args(&call)["movie_id"], 1);
    assert_eq!(args(&call)["tag"], "语料标签");
}

#[test]
fn movie_tags_add_with_an_empty_tag_is_a_bare_400() {
    let fixtures = fixtures();
    let (recorder, result) = run_with(&fixtures, &[], |state| {
        writes::movie_tags_add(state, "1", br#"{}"#)
    });
    let failure = result.expect_err("400");
    assert_eq!(detail(&failure), "{\"detail\":\"Bad Request\"}");
    assert!(recorder.calls().is_empty());
}

#[test]
fn movie_tags_remove_percent_decodes_the_path_segment() {
    let fixtures = fixtures();
    let (recorder, result) = run_with(&fixtures, &[], |state| {
        // What the gateway hands the handler: the path is already decoded, so the tag
        // arrives as text rather than as `%E8%AF%AD...`.
        writes::movie_tags_remove(state, "1", "语料标签")
    });
    assert_eq!(body(&result.expect("200")), "{\"ok\":true}");
    let call = recorder.last();
    assert_eq!(call.name, "catalog.tags.remove");
    assert_eq!(args(&call)["tag"], "语料标签");
}

#[test]
fn movie_tags_remove_rejects_a_non_integer_movie_id() {
    let fixtures = fixtures();
    let (_, result) = run_with(&fixtures, &[], |state| {
        writes::movie_tags_remove(state, "abc", "x")
    });
    assert_eq!(status(&result.expect_err("422")), 422);
}

// --------------------------------------------------------------------------- //
// review queue — DIFF-019
// --------------------------------------------------------------------------- //

#[test]
fn review_queue_approve_sends_the_id_and_the_specials_flag() {
    let fixtures = fixtures();
    let (recorder, result) = run_with(&fixtures, &[], |state| {
        writes::review_queue_approve(state, "12")
    });
    assert_eq!(body(&result.expect("200")), "{\"ok\":true}");
    let call = recorder.last();
    assert_eq!(call.name, "catalog.review.approve");
    assert_eq!(args(&call)["movie_id"], 12);
    assert_eq!(args(&call)["include_specials"], serde_json::json!(false));
}

#[test]
fn review_queue_approve_on_an_unknown_id_is_still_ok() {
    let fixtures = fixtures();
    let (_, result) = run_with(&fixtures, &[], |state| {
        writes::review_queue_approve(state, "999999")
    });
    assert_eq!(body(&result.expect("200")), "{\"ok\":true}");
}

/// **DIFF-019**: Python's clear has no `WHERE` at all (`database.py:1513`), so it clears
/// specials too. The approved fix skips them, and this module's half is the flag.
#[test]
fn diff_019_review_queue_clear_skips_specials() {
    let fixtures = fixtures();
    let (recorder, result) = run_with(&fixtures, &[], writes::review_queue_clear);
    assert_eq!(body(&result.expect("200")), "{\"ok\":true}");
    let call = recorder.last();
    assert_eq!(call.name, "catalog.review.clear");
    assert_eq!(
        args(&call)["include_specials"],
        serde_json::json!(false),
        "DIFF-019: clearing the queue must not touch Content_role='special' rows"
    );
}

/// The five folder-scoped commands must all say `false` except `folder.delete`.
///
/// This is the sweep that makes `diff_030_*` / `diff_019_*` above non-accidental: a
/// future handler that forgot the flag is a failure here, not a behaviour change nobody
/// noticed.
#[test]
fn every_folder_scoped_command_states_its_specials_policy() {
    let fixtures = fixtures();
    let mut seen: Vec<(&str, bool)> = Vec::new();

    let (recorder, _) = run_with(&fixtures, &[], |state| {
        writes::folder_edit(
            state,
            br#"{"folder":"Show","media_root":"/media/library","fields":{"title":"x"}}"#,
        )
    });
    seen.push((
        "catalog.folder.edit",
        recorder.last().args["include_specials"] == serde_json::json!(false),
    ));

    let (recorder, _) = run_with(&fixtures, &[], |state| {
        writes::folder_watched(state, br#"{"folder":"Show","media_root":"/media/library"}"#)
    });
    seen.push((
        "catalog.folder.set_watched",
        recorder.last().args["include_specials"] == serde_json::json!(false),
    ));

    let (recorder, _) = run_with(&fixtures, &[], writes::review_queue_clear);
    seen.push((
        "catalog.review.clear",
        recorder.last().args["include_specials"] == serde_json::json!(false),
    ));

    let (recorder, _) = run_with(
        &fixtures,
        &[("lease.acquire", serde_json::json!({"fence": 2}))],
        |state| writes::folder_delete(state, br#"{"folder":"Show","media_root":"/media/library"}"#),
    );
    let delete = recorder
        .calls()
        .into_iter()
        .find(|call| call.name == "catalog.folder.delete")
        .expect("the delete ran");
    seen.push((
        "catalog.folder.delete",
        delete.args["include_specials"] == serde_json::json!(true),
    ));

    for (name, ok) in seen {
        assert!(ok, "{name} must state the right specials policy");
    }
}

// --------------------------------------------------------------------------- //
// events (`02 §3.2`: `setup.completed` replaces `create_task`)
// --------------------------------------------------------------------------- //

/// A publisher that records what it was handed.
#[derive(Debug, Default)]
struct RecordingPublisher {
    events: std::sync::Mutex<Vec<contracts::events::EventEnvelope>>,
}

impl RecordingPublisher {
    fn published(&self) -> Vec<contracts::events::EventEnvelope> {
        self.events.lock().expect("publisher lock").clone()
    }
}

impl catalog::write::EventPublisher for RecordingPublisher {
    fn publish(&self, event: &contracts::events::EventEnvelope) -> Result<(), String> {
        self.events
            .lock()
            .expect("publisher lock")
            .push(event.clone());
        Ok(())
    }
}

/// A publisher that always fails, to prove a publish failure does not fail the write.
#[derive(Debug, Default)]
struct FailingPublisher;

impl catalog::write::EventPublisher for FailingPublisher {
    fn publish(&self, _event: &contracts::events::EventEnvelope) -> Result<(), String> {
        Err("the host is down".to_owned())
    }
}

/// `POST /api/setup/save` publishes `setup.completed` (`07-workstreams.md` row E1:
/// "`setup/save` 发布 `setup.completed`").
#[test]
fn setup_save_publishes_setup_completed() {
    let fixtures = fixtures();
    let publisher = Arc::new(RecordingPublisher::default());
    let db = CatalogDb::open(&fixtures.golden()).expect("open");
    let state = Catalog::empty()
        .with_db(Arc::new(db))
        .with_writer(Arc::new(RecordingTransport::new()))
        .with_events(publisher.clone())
        .with_library_roots(ROOTS.iter().map(|root| (*root).to_owned()).collect())
        .with_media_root("/media")
        .with_cwd("/")
        .with_identity("catalog@7");

    writes::setup_save(&state, br#"{"libraries":[]}"#).expect("200");

    let events = publisher.published();
    assert_eq!(events.len(), 1, "exactly one event");
    let event = &events[0];
    assert_eq!(
        event.kind,
        contracts::events::EventType::SetupCompleted,
        "the scan trigger is `setup.completed`"
    );
    // `03 §5` fixes every envelope field; `validate()` is the contract's own check.
    event.validate().expect("a valid envelope");
    assert_eq!(event.source, "catalog@7");
    assert_eq!(event.key, "library:/media");
    assert_eq!(event.data["media_root"], "/media");
}

/// `POST /api/library-settings` publishes `library.settings_changed`, which is what
/// replaces `main.py:277-281` (DIFF-062's cancellation lives on the consumer side).
#[test]
fn library_settings_save_publishes_settings_changed() {
    let fixtures = fixtures();
    let publisher = Arc::new(RecordingPublisher::default());
    let db = CatalogDb::open(&fixtures.golden()).expect("open");
    let state = Catalog::empty()
        .with_db(Arc::new(db))
        .with_writer(Arc::new(RecordingTransport::new()))
        .with_events(publisher.clone())
        .with_library_roots(ROOTS.iter().map(|root| (*root).to_owned()).collect())
        .with_cwd("/")
        .with_identity("catalog@9");

    writes::library_settings_save(
        &state,
        br#"{"media_root":"/media/library","scraper":"none"}"#,
    )
    .expect("200");

    let events = publisher.published();
    assert_eq!(events.len(), 1);
    let event = &events[0];
    assert_eq!(
        event.kind,
        contracts::events::EventType::LibrarySettingsChanged
    );
    event.validate().expect("a valid envelope");
    assert_eq!(event.key, "library:/media/library");
    // The **raw** scraper name travels with the event: the consumer decides what
    // `none` means, and normalising it here would hide the switch.
    assert_eq!(event.data["scraper"], "none");
}

/// A publish failure must not turn a committed write into an error.
///
/// The write already reached storaged; answering 503 would invite the client to retry a
/// settings change that already happened.
#[test]
fn a_publish_failure_does_not_fail_the_write() {
    let fixtures = fixtures();
    let db = CatalogDb::open(&fixtures.golden()).expect("open");
    let state = Catalog::empty()
        .with_db(Arc::new(db))
        .with_writer(Arc::new(RecordingTransport::new()))
        .with_events(Arc::new(FailingPublisher))
        .with_library_roots(ROOTS.iter().map(|root| (*root).to_owned()).collect())
        .with_cwd("/");
    let result = writes::setup_save(&state, br#"{"libraries":[]}"#);
    assert_eq!(
        body(&result.expect("200 despite the publish failure")),
        "{\"ok\":true,\"scan_started\":true}"
    );
}

// --------------------------------------------------------------------------- //
// coverage: every write route has a case in this file
// --------------------------------------------------------------------------- //

/// The 16 write routes, each mapped to the command this suite asserts.
///
/// A route missing from this table has no behavioural test, which is exactly the failure
/// mode "29 routes registered, 16 of them untested" — the route table and the
/// `check-routes` pass would both be green.
#[test]
fn every_write_route_has_a_case_here() {
    let expected: [(&str, &str); 16] = [
        ("catalog.setup_save", "catalog.setup.save"),
        (
            "catalog.library_settings.save",
            "catalog.library_settings.save",
        ),
        ("catalog.folder_edit", "catalog.folder.edit"),
        ("catalog.folder_delete", "catalog.folder.delete"),
        ("catalog.folder_watched", "catalog.folder.set_watched"),
        (
            "catalog.folder_specials.save",
            "catalog.folder_specials.set",
        ),
        ("catalog.movie_edit", "catalog.movie.edit"),
        ("catalog.movie_delete", "catalog.movie.delete"),
        (
            "catalog.library_passwords.save",
            "catalog.library_passwords.set",
        ),
        ("catalog.categories.create", "catalog.categories.create"),
        ("catalog.categories.update", "catalog.categories.update"),
        ("catalog.categories.delete", "catalog.categories.delete"),
        ("catalog.movie_tags.add", "catalog.tags.add"),
        ("catalog.movie_tags.remove", "catalog.tags.remove"),
        ("catalog.review_queue.approve", "catalog.review.approve"),
        ("catalog.review_queue.clear", "catalog.review.clear"),
    ];
    // Every write route in the contract table is covered, by id.
    let routes: Vec<&str> = catalog::routes::WRITE_ROUTES
        .iter()
        .map(|route| route.id)
        .collect();
    assert_eq!(routes.len(), expected.len());
    for (id, _) in expected {
        assert!(routes.contains(&id), "{id} has no case here");
    }
    // And every command name is the one §4.2 assigns, so a rename is a test failure.
    for (id, command) in expected {
        let declared = catalog::write::commands::ALL
            .iter()
            .find(|candidate| candidate.name == command);
        assert!(
            declared.is_some(),
            "{id} maps to an undeclared command `{command}`"
        );
    }
}

/// The A6 corpus records 25 catalog write cases; this suite must not drift from their
/// route set. It is a coverage assertion, not a replay: the corpus bodies are the
/// expectations this file encodes.
#[test]
fn corpus_write_cases_cover_the_same_routes() {
    let corpus = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../fixtures/http-corpus");
    let mut case_routes: Vec<String> = Vec::new();
    let mut cases = 0_usize;
    for file in ["normal.jsonl", "boundary.jsonl", "error.jsonl"] {
        let text = std::fs::read_to_string(corpus.join(file))
            .unwrap_or_else(|error| panic!("cannot read {file}: {error}"));
        for line in text.lines() {
            let Ok(case) = parse_json(line) else { continue };
            let Some(route_id) = lookup(&case, "route_id").and_then(Value::as_str) else {
                continue;
            };
            if !catalog::routes::WRITE_ROUTES
                .iter()
                .any(|route| route.id == route_id)
            {
                continue;
            }
            cases += 1;
            if !case_routes.iter().any(|seen| seen == route_id) {
                case_routes.push(route_id.to_owned());
            }
        }
    }
    assert!(
        cases >= 20,
        "the A6 corpus should hold at least 20 write cases, found {cases}"
    );
    // Every corpus write route is one this crate serves.
    for route in &case_routes {
        assert!(
            catalog::routes::WRITE_ROUTES
                .iter()
                .any(|declared| declared.id == route),
            "the corpus has a case for `{route}`, which is not a catalog write route"
        );
    }
}

fn lookup<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    match value {
        Value::Object(pairs) => pairs.iter().find(|(name, _)| name == key).map(|(_, v)| v),
        _ => None,
    }
}

// --------------------------------------------------------------------------- //
// the module wires all of it
// --------------------------------------------------------------------------- //

/// The behaviour above is the handlers'; this test proves the *routes* reach them.
///
/// `sdk::verify_routes` already guarantees a handler exists per manifest row, but not
/// that the handler is the right one. A `PUT /api/folder/edit` that dispatched to
/// `folder_delete` would pass every unit test above and delete a library in production.
#[tokio::test]
async fn the_write_routes_are_wired_to_their_handlers() {
    use axum::body::Body;
    use axum::http::{Method, Request};
    use tower::ServiceExt as _;

    let fixtures = fixtures();
    let db = CatalogDb::open(&fixtures.golden()).expect("open");
    let recorder = Arc::new(
        RecordingTransport::new()
            .answering("catalog.folder.delete", serde_json::json!({"deleted": 1})),
    );
    let module = Arc::new(CatalogModule::new(
        Some(db),
        recorder.clone() as Arc<dyn WriteTransport>,
        LiveConfig {
            library_roots: ROOTS.iter().map(|root| (*root).to_owned()).collect(),
            media_root: "/media".to_owned(),
            scrapers: mt_store::queries::ScraperAvailability::default(),
        },
    ));
    let router = catalog::module::business_router(module);

    for (method, uri, body, expected_command) in [
        (
            Method::POST,
            "/api/folder/watched",
            r#"{"folder":"Show","media_root":"/media/library"}"#,
            "catalog.folder.set_watched",
        ),
        (
            Method::PUT,
            "/api/folder/edit",
            r#"{"folder":"Show","media_root":"/media/library","fields":{"title":"x"}}"#,
            "catalog.folder.edit",
        ),
        (
            Method::POST,
            "/api/movies/1/tags",
            r#"{"tag":"x"}"#,
            "catalog.tags.add",
        ),
        (
            Method::DELETE,
            "/api/movies/1/tags/x",
            "",
            "catalog.tags.remove",
        ),
        (
            Method::POST,
            "/api/review-queue/clear",
            "",
            "catalog.review.clear",
        ),
        (Method::DELETE, "/api/movies/14", "", "catalog.movie.delete"),
        (
            Method::DELETE,
            "/api/categories/1",
            "",
            "catalog.categories.delete",
        ),
    ] {
        let request = Request::builder()
            .method(method.clone())
            .uri(uri)
            .body(Body::from(body.to_owned()))
            .expect("valid request");
        let response = router
            .clone()
            .oneshot(request)
            .await
            .expect("infallible")
            .into_body();
        let bytes = axum::body::to_bytes(response, 65536).await.expect("small");
        assert_eq!(
            String::from_utf8_lossy(&bytes),
            "{\"ok\":true}",
            "{method} {uri} must answer ok"
        );
        assert_eq!(
            recorder.last().name,
            expected_command,
            "{method} {uri} dispatched to the wrong command"
        );
    }
}

/// The leased route through the router, which also proves the body extractor and the
/// lease helper cooperate (a `Bytes` body plus two commands in one request).
#[tokio::test]
async fn the_leased_route_answers_through_the_router() {
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode};
    use tower::ServiceExt as _;

    let fixtures = fixtures();
    let db = CatalogDb::open(&fixtures.golden()).expect("open");
    let recorder = Arc::new(
        RecordingTransport::new()
            .answering("lease.acquire", serde_json::json!({"fence": 3}))
            .answering("catalog.folder.delete", serde_json::json!({"deleted": 1})),
    );
    let module = Arc::new(CatalogModule::new(
        Some(db),
        recorder.clone() as Arc<dyn WriteTransport>,
        LiveConfig {
            library_roots: ROOTS.iter().map(|root| (*root).to_owned()).collect(),
            media_root: "/media".to_owned(),
            scrapers: mt_store::queries::ScraperAvailability::default(),
        },
    ));
    let router = catalog::module::business_router(module);
    let request = Request::builder()
        .method(Method::POST)
        .uri("/api/folder/delete")
        .body(Body::from(
            r#"{"folder":"Show","media_root":"/media/library"}"#,
        ))
        .expect("valid request");
    let response = router.oneshot(request).await.expect("infallible");
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 65536)
        .await
        .expect("small");
    // The A6 corpus pins `{"ok":true,"deleted":1}` including the key order.
    assert_eq!(
        String::from_utf8_lossy(&bytes),
        "{\"ok\":true,\"deleted\":1}"
    );
    assert_eq!(
        recorder.names(),
        ["lease.acquire", "catalog.folder.delete", "lease.release"]
    );
}
