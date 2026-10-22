//! The 16 write handlers (E1b).
//!
//! Every handler is a thin translation of one Python function, exactly like the read
//! half, with one structural difference: **nothing here writes SQL**. ADR-006 sends
//! every mutation to storaged, so a handler's job is
//!
//! 1. reproduce FastAPI's validation order and detail strings byte-for-byte (the A6
//!    corpus pins 25 of these cases), then
//! 2. build the `storage-api` envelope with the right arguments, and
//! 3. turn the command's answer into the shape Python returned.
//!
//! | handler | Python | command | note |
//! |---|---|---|---|
//! | [`setup_save`] | `main.py:238` | `catalog.setup.save` | publishes `setup.completed` |
//! | [`library_settings_save`] | `main.py:268` | `catalog.library_settings.save` | DIFF-062 |
//! | [`folder_edit`] | `main.py:569` | `catalog.folder.edit` | **DIFF-030** |
//! | [`folder_delete`] | `main.py:585` | `catalog.folder.delete` | **holds a lease** |
//! | [`folder_watched`] | `main.py:600` | `catalog.folder.set_watched` | |
//! | [`folder_specials_save`] | `main.py:623` | `catalog.folder_specials.set` | returns the GET body |
//! | [`movie_edit`] | `main.py:741` | `catalog.movie.edit` | five writable columns |
//! | [`movie_delete`] | `main.py:864` | `catalog.movie.delete` | |
//! | [`library_passwords_save`] | `main.py:795` | `catalog.library_passwords.set` | |
//! | [`categories_create`] | `main.py:830` | `catalog.categories.create` | DIFF-051 |
//! | [`categories_update`] | `main.py:835` | `catalog.categories.update` | DIFF-051 |
//! | [`categories_delete`] | `main.py:841` | `catalog.categories.delete` | |
//! | [`movie_tags_add`] | `main.py:849` | `catalog.tags.add` | empty tag → bare 400 |
//! | [`movie_tags_remove`] | `main.py:858` | `catalog.tags.remove` | |
//! | [`review_queue_approve`] | `main.py:878` | `catalog.review.approve` | **DIFF-019** |
//! | [`review_queue_clear`] | `main.py:885` | `catalog.review.clear` | **DIFF-019** |
//!
//! # DIFF-019 and DIFF-030 are carried by the command arguments, not by SQL here
//!
//! Both are "the Python statement forgot a `content_role` filter". This module cannot
//! write the filter (red line 3), so it **sends the intent**:
//! `include_specials: false` on every folder-scoped command whose Python counterpart
//! lacks the filter (DIFF-030's three plus DIFF-019's clear), and
//! `include_specials: true` on `catalog.folder.delete` (deleting a whole directory
//! deletes its specials — that is correct, and the registry says so).
//! `tests/writes.rs` asserts the flag on every one of them, so the intent cannot be
//! dropped silently while storaged's implementation is still missing; see
//! `docs/rust-refactor/lanes/E/E1b.md` §6 for the exact state of that gap.
//!
//! # Why the validation order matters more than it looks
//!
//! `PUT /api/folder/edit` with no `folder` and a bad `media_root` must answer
//! `400 folder required`, not `404 media_root not found`: Python checks `folder` first
//! (`main.py:573-576`). The A6 corpus has a case for each, so the order is observable
//! rather than cosmetic.

use mt_store::pyjson::Value;
use storage_api::{CmdRequest, Fence, Scope};

use crate::body::{parse_dict_body, Body};
use crate::failure::Failure;
use crate::handlers::require_enabled_media_root;
use crate::query::path_int;
use crate::state::Catalog;
use crate::write::{
    commands, event_source, fenced, iso8601_now, leases, to_json, ulid_now, unfenced,
    write_failure, Command, Outcome,
};

/// The lease time to live for `folder.delete`.
///
/// `03 §4.1` gives the shape and storaged bounds it to `1_000..=600_000` ms
/// (`services/storaged/src/lease.rs`). Five seconds is deliberate: the lease exists to
/// serialize one destructive operation, not to hold a library, so it should expire
/// quickly if this process dies mid-delete. It is released on every path regardless —
/// see [`with_library_lease`].
pub const FOLDER_DELETE_LEASE_MS: u64 = 5_000;

/// Runs one `command` with `request`, mapping a failure to the client's answer.
fn run(state: &Catalog, command: Command, request: CmdRequest) -> Result<Outcome, Failure> {
    state
        .writer
        .command(command.name, &request)
        .map_err(|error| write_failure(&error))
}

/// `lease.acquire`, which `storaged` owns (`03 §4.1`).
///
/// `storaged`-owned rather than catalog-owned, which is why the owner check in
/// `services/storaged/src/http.rs` lets any module holding the internal token call it.
const LEASE_ACQUIRE: Command = Command {
    name: leases::ACQUIRE,
    owner: "storaged",
    fenced: false,
};
/// `lease.release`.
const LEASE_RELEASE: Command = Command {
    name: leases::RELEASE,
    owner: "storaged",
    fenced: false,
};

/// Runs `body` inside a library lease, releasing it even when `body` fails.
///
/// # Why a helper rather than four inline calls
///
/// `03 §4.2` marks exactly one catalog command as fenced, but the choreography —
/// acquire, run with the fence, release on **every** path — is the part a test must be
/// able to see. Writing it once means:
///
/// * a failed acquire is a `503` (storaged is not there) rather than an attempt to
///   write without a fence;
/// * a failed release is logged and does **not** turn a successful delete into an
///   error, because the data change already happened and the lease expires on its own
///   (`lease.rs`: an expired holder is replaced on the next acquire);
/// * the fence is never defaulted: [`Fence`] has no `Default`, so a missing grant is a
///   compile error here.
///
/// # Errors
///
/// Whatever `body` returns, or [`Failure::storage_unavailable`] when the lease cannot
/// be acquired, or the frozen `500` when the grant carries no fence.
fn with_library_lease<T>(
    state: &Catalog,
    media_root: &str,
    body: impl FnOnce(Scope, Fence) -> Result<T, Failure>,
) -> Result<T, Failure> {
    let scope = Scope::library(media_root).map_err(|error| {
        tracing::error!(
            media_root,
            error = error.to_string().as_str(),
            "cannot build a lease scope for this media root"
        );
        Failure::internal()
    })?;

    let grant = run(
        state,
        LEASE_ACQUIRE,
        unfenced(serde_json::json!({
            "scope": scope.as_str(),
            "holder": state.identity,
            "ttl_ms": FOLDER_DELETE_LEASE_MS,
        })),
    )?;
    let Some(fence) = grant.fence() else {
        // A granted lease without a fence would mean writing unguarded, which is
        // exactly what §4.1 forbids; refuse rather than guess a value.
        tracing::error!(
            scope = scope.as_str(),
            result = grant.result.to_string().as_str(),
            "lease.acquire answered without a fence"
        );
        return Err(Failure::internal());
    };
    tracing::debug!(
        scope = scope.as_str(),
        fence = fence.value(),
        holder = state.identity,
        "acquired the folder-delete lease"
    );

    let result = body(scope.clone(), fence);

    // Release on every path: a delete that failed half-way must not keep the library
    // locked for the TTL, and a successful one must not either.
    match run(
        state,
        LEASE_RELEASE,
        unfenced(serde_json::json!({
            "scope": scope.as_str(),
            "fence": fence.value(),
        })),
    ) {
        Ok(_) => tracing::debug!(
            scope = scope.as_str(),
            fence = fence.value(),
            "released the folder-delete lease"
        ),
        Err(error) => tracing::warn!(
            scope = scope.as_str(),
            fence = fence.value(),
            status = error.status().as_u16(),
            "could not release the folder-delete lease; it will expire on its own"
        ),
    }
    result
}

/// `POST /api/setup/save` (`main.py:238`).
///
/// Python sets `settings.tmdb_access_token` **in-process**, then schedules
/// `run_startup_scan()`. Rust must not write config from a module (the host owns
/// `config.json`), so the token travels with the command and the scan is triggered by
/// publishing `setup.completed` (02-architecture.md §3.2). The response is Python's
/// verbatim: `{"ok": true, "scan_started": true}` — the flag means "the event was
/// published", not "the scan finished", which is what `create_task` meant too.
///
/// # Errors
///
/// A 422 for a body that is not a JSON object, or a 503 when storaged is unreachable.
pub fn setup_save(state: &Catalog, body: &[u8]) -> Result<Value, Failure> {
    let body = parse_dict_body(body)?;
    let libraries = body
        .get("libraries")
        .map(to_json)
        .unwrap_or_else(|| serde_json::json!([]));

    // `(data.get("tmdb_access_token") or data.get("tmdb_token") or "").strip()`, then
    // `.removeprefix("Bearer ").strip()` — order matters: the prefix is stripped after
    // the first strip, and the result is stripped again.
    let raw = body
        .string("tmdb_access_token")
        .filter(|value| !value.is_empty())
        .or_else(|| body.string("tmdb_token"))
        .unwrap_or_default();
    let token = raw
        .trim()
        .strip_prefix("Bearer ")
        .map_or_else(|| raw.trim().to_owned(), |rest| rest.trim().to_owned());

    let written = run(
        state,
        commands::SETUP_SAVE,
        unfenced(serde_json::json!({
            "libraries": libraries,
            "tmdb_access_token": token,
        })),
    )?;

    // `02 §3.2`: `setup.completed` replaces Python's `asyncio.create_task(
    // run_startup_scan())`. `library:` is the key prefix §5 assigns to this type, and
    // the configured base root is the scope the scan will walk.
    //
    // A publish failure does **not** fail the request: see `EventPublisher`'s docs.
    // `scan_started` reports what Python's flag reported — that the trigger was
    // issued, not that the scan finished.
    let event = contracts::events::EventEnvelope::new(
        ulid_now(),
        contracts::events::EventType::SetupCompleted,
        event_source(&state.identity),
        iso8601_now(),
        format!("library:{}", state.media_root),
        data_object([
            (
                "media_root",
                serde_json::Value::String(state.media_root.clone()),
            ),
            (
                "libraries",
                written.result.get("libraries").cloned().unwrap_or_default(),
            ),
        ]),
    );
    publish_best_effort(state, &event);
    Ok(Value::object([
        ("ok", Value::Bool(true)),
        ("scan_started", Value::Bool(true)),
    ]))
}

/// Publishes `event`, logging rather than failing.
///
/// `02 §3.2` makes these events the trigger for another module's work (a scan, a
/// scrape). The write they accompany has already committed — `storaged` answered 2xx
/// — so turning a publish failure into an error would tell the client its write failed
/// when it did not, and a retry would write twice.
fn publish_best_effort(state: &Catalog, event: &contracts::events::EventEnvelope) {
    if let Err(error) = state.events.publish(event) {
        tracing::warn!(
            event = event.kind.as_str(),
            key = event.key.as_str(),
            error = error.as_str(),
            "could not publish an event; the write it describes already committed"
        );
    }
}

/// The `serde_json::Map` an [`contracts::events::EventEnvelope`] takes as `data`.
///
/// §5's schema defines `data` as an object per event type, so the constructor is typed
/// rather than `Value`: a caller cannot accidentally send an array.
fn data_object<const N: usize>(
    pairs: [(&str, serde_json::Value); N],
) -> serde_json::Map<String, serde_json::Value> {
    pairs
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

/// `POST /api/library-settings` (`main.py:268`).
///
/// `media_root` is required **before** canonicalisation, and a canonical form
/// overrides the body's value. DIFF-062 ("switching to `none` must really cancel")
/// becomes an event after the write: `library.settings_changed` carries the
/// cancellation intent to metadata/scan, which is what `02 §3.2` assigns to it.
///
/// # Errors
///
/// `400 media_root required`, a 422 for a non-object body, or a 503.
pub fn library_settings_save(state: &Catalog, body: &[u8]) -> Result<Value, Failure> {
    let body = parse_dict_body(body)?;
    let media_root = body.string("media_root").unwrap_or_default();
    if media_root.is_empty() {
        return Err(Failure::text(400, "media_root required"));
    }
    let media_root =
        crate::config::canonical_media_root(&media_root, &state.library_roots, &state.cwd)
            .unwrap_or(media_root);

    // `data.get("scraper")` is normalised by `_valid_scraper` inside
    // `save_library_settings` (`database.py:1303-1312`), so the raw value goes over the
    // wire and storaged applies the same normalisation the read path uses. Doing it
    // here would duplicate `valid_scraper` in a second process.
    let scraper = body.string("scraper").unwrap_or_default();
    let tmdb_key = body.string("tmdb_key").unwrap_or_default();
    let password_hash = body
        .string("password_hash")
        .filter(|value| !value.is_empty())
        .map_or(serde_json::Value::Null, serde_json::Value::String);
    // `data.get("enabled", 1)`: a present value is passed through as Python would.
    let enabled = body
        .get("enabled")
        .map(to_json)
        .unwrap_or_else(|| serde_json::json!(1));

    let scraper_sent = scraper.clone();
    run(
        state,
        commands::LIBRARY_SETTINGS_SAVE,
        unfenced(serde_json::json!({
            "media_root": media_root,
            "scraper": scraper,
            "tmdb_key": tmdb_key,
            "password_hash": password_hash,
            "enabled": enabled,
        })),
    )?;

    // `02 §3.2`: `library.settings_changed` is what replaces `main.py:277-281`.
    // DIFF-062 ("switching to `none` must really cancel") is that event's job: metadata
    // and scan react to `scraper == "none"` by cancelling and clearing. The module
    // publishes the change and does not cancel anything itself, because the scrape runs
    // in another process.
    let event = contracts::events::EventEnvelope::new(
        ulid_now(),
        contracts::events::EventType::LibrarySettingsChanged,
        event_source(&state.identity),
        iso8601_now(),
        format!("library:{media_root}"),
        data_object([
            ("media_root", serde_json::Value::String(media_root.clone())),
            ("scraper", serde_json::Value::String(scraper_sent)),
        ]),
    );
    publish_best_effort(state, &event);
    Ok(ok_true())
}

/// `PUT /api/folder/edit` (`main.py:569`), with **DIFF-030**.
///
/// Validation order is Python's: `folder` first, then `_require_enabled_media_root`,
/// then the field whitelist. `fields` accepts only `title` / `release_date` /
/// `duration`, and an empty selection is `400 No fields to update` — which the A6
/// corpus pins twice (`catalog.folder_edit.no-fields`).
///
/// # DIFF-030
///
/// The Python `UPDATE` (`scanner.py:1751`) has no `content_role` filter, so editing
/// `Show` renames `Show/sp`'s specials too. The command carries
/// `include_specials: false`, which is that filter expressed as an argument; see the
/// module docs for why the filter cannot live here.
///
/// # Errors
///
/// `400 folder required`, `_require_enabled_media_root`'s three rejections,
/// `400 No fields to update`, a 422 for a non-object body, or a 503.
pub fn folder_edit(state: &Catalog, body: &[u8]) -> Result<Value, Failure> {
    let body = parse_dict_body(body)?;
    let folder = body.string("folder").unwrap_or_default();
    let media_root = body.string("media_root").unwrap_or_default();
    if folder.is_empty() {
        return Err(Failure::text(400, "folder required"));
    }
    let media_root = require_enabled_media_root(state, &media_root)?;

    // `for f in ("title", "release_date", "duration"): if f in fields and fields[f]`
    // — truthiness, not presence: `{"title": ""}` is "no fields".
    let mut fields = serde_json::Map::new();
    if let Some(object) = body.get("fields") {
        if let Some(pairs) = to_json(object).as_object() {
            for name in ["title", "release_date", "duration"] {
                if let Some(value) = pairs.get(name) {
                    if !is_falsy(value) {
                        fields.insert(name.to_owned(), value.clone());
                    }
                }
            }
        }
    }
    if fields.is_empty() {
        return Err(Failure::text(400, "No fields to update"));
    }

    run(
        state,
        commands::FOLDER_EDIT,
        unfenced(serde_json::json!({
            "folder_levels": folder,
            "media_root": media_root,
            "fields": serde_json::Value::Object(fields),
            "include_specials": false,
        })),
    )?;
    Ok(ok_true())
}

/// `POST /api/folder/delete` (`main.py:585`).
///
/// The one catalog route that holds a lease (`03 §4.2`). Its answer is Python's
/// `{"ok": true, "deleted": n}`, and the A6 corpus records `{"ok":true,"deleted":1}`.
///
/// # No special-set filter, on purpose
///
/// `delete_folder_movies` (`scanner.py:1766`) is the documented exception: the user
/// asked to delete the whole directory, so its specials go with it. The command says
/// `include_specials: true` so a future storaged cannot "helpfully" leave orphans
/// behind, and `tests/writes.rs` pins the flag.
///
/// # Errors
///
/// `400 folder required`, `_require_enabled_media_root`'s rejections, a 422 for a
/// non-object body, or a 503 when the lease or the delete cannot be done.
pub fn folder_delete(state: &Catalog, body: &[u8]) -> Result<Value, Failure> {
    let body = parse_dict_body(body)?;
    let folder = body.string("folder").unwrap_or_default();
    let media_root = body.string("media_root").unwrap_or_default();
    if folder.is_empty() {
        return Err(Failure::text(400, "folder required"));
    }
    let media_root = require_enabled_media_root(state, &media_root)?;

    with_library_lease(state, &media_root, |scope, fence| {
        let outcome = run(
            state,
            commands::FOLDER_DELETE,
            fenced(
                scope,
                fence,
                serde_json::json!({
                    "folder_levels": folder,
                    "media_root": media_root,
                    "include_specials": true,
                }),
            ),
        )?;
        Ok(Value::object([
            ("ok", Value::Bool(true)),
            ("deleted", Value::Int(outcome.deleted() as i64)),
        ]))
    })
}

/// `POST /api/folder/watched` (`main.py:600`).
///
/// `watched` defaults to `true`, and a **non-empty** `media_root` is validated while an
/// empty one is passed through unvalidated — Python's `if media_root:` guard, which is
/// why `set_folder_tag` has four statement variants (`database.py:1176-1213`).
///
/// # Errors
///
/// `400 folder required`, `_require_enabled_media_root`'s rejections when a root is
/// given, a 422 for a non-object body, or a 503.
pub fn folder_watched(state: &Catalog, body: &[u8]) -> Result<Value, Failure> {
    let body = parse_dict_body(body)?;
    let folder = body.string("folder").unwrap_or_default();
    let media_root = body.string("media_root").unwrap_or_default();
    let watched = body
        .get("watched")
        .map(to_json)
        .is_none_or(|value| !is_falsy(&value));
    if folder.is_empty() {
        return Err(Failure::text(400, "folder required"));
    }
    let media_root = if media_root.is_empty() {
        String::new()
    } else {
        require_enabled_media_root(state, &media_root)?
    };

    run(
        state,
        commands::FOLDER_SET_WATCHED,
        unfenced(serde_json::json!({
            "folder_levels": folder,
            "media_root": media_root,
            "tag": "watched",
            "add": watched,
            // `set_folder_tag` is one of the statements that already carries the
            // filter in Python (`database.py:1185`), so this is a fidelity flag rather
            // than a DIFF fix.
            "include_specials": false,
        })),
    )?;
    Ok(ok_true())
}

/// `POST /api/folder/specials` (`main.py:623`).
///
/// Writes the visibility flag, then answers **the same body as the GET** — which is
/// why this handler re-runs the read query instead of echoing the flag. The A6 corpus
/// case answers `{"show_specials":false,"special_count":2,"movies":[]}`: the count
/// comes from the database, not from the request.
///
/// # Errors
///
/// `400 folder required`, `_require_enabled_media_root`'s rejections, a 422, a 503, or
/// a storage failure while reading the folder back.
pub fn folder_specials_save(state: &Catalog, body: &[u8]) -> Result<Value, Failure> {
    let body = parse_dict_body(body)?;
    let folder = body.string("folder").unwrap_or_default();
    let media_root = body.string("media_root").unwrap_or_default();
    // `bool(data.get("show_specials", False))`
    let show_specials = body
        .get("show_specials")
        .map(to_json)
        .is_some_and(|value| !is_falsy(&value));
    if folder.is_empty() {
        return Err(Failure::text(400, "folder required"));
    }
    let media_root = require_enabled_media_root(state, &media_root)?;

    run(
        state,
        commands::FOLDER_SPECIALS_SET,
        unfenced(serde_json::json!({
            "media_root": media_root,
            "folder_levels": folder,
            "show_specials": show_specials,
        })),
    )?;

    // The GET half: same query, same shape (`main.py:629` returns
    // `await get_folder_specials(folder, media_root)` with the default
    // `include_movies=False`).
    let db = state.require_db()?;
    let specials = crate::handlers::query_or_500(db.with(|store| {
        mt_store::queries::get_folder_specials(store.connection(), &folder, &media_root, false)
    }))?;
    Ok(specials.to_value())
}

/// `PUT /api/movies/{movie_id}` (`main.py:741`).
///
/// Five writable columns, in the order Python appends them (`title`, `code`,
/// `actress`, `release_date`, `duration`), with `updated_at` appended by the command.
/// Presence, not truthiness, decides here: `{"title": null}` **is** a field (Python
/// checks `if f in data`), unlike `folder_edit`'s `if fields[f]`.
///
/// # Errors
///
/// A 422 for a non-integer id or a non-object body, `400 No fields to update`, or a
/// 503.
pub fn movie_edit(state: &Catalog, movie_id: &str, body: &[u8]) -> Result<Value, Failure> {
    let movie_id = path_int("movie_id", movie_id)?;
    let body = parse_dict_body(body)?;
    let mut fields = serde_json::Map::new();
    for name in ["title", "code", "actress", "release_date", "duration"] {
        if body.contains(name) {
            let value = body
                .get(name)
                .map(to_json)
                .unwrap_or(serde_json::Value::Null);
            fields.insert(name.to_owned(), value);
        }
    }
    if fields.is_empty() {
        return Err(Failure::text(400, "No fields to update"));
    }
    run(
        state,
        commands::MOVIE_EDIT,
        unfenced(serde_json::json!({
            "movie_id": movie_id,
            "fields": serde_json::Value::Object(fields),
        })),
    )?;
    Ok(ok_true())
}

/// `DELETE /api/movies/{movie_id}` (`main.py:864`).
///
/// A missing id is still `200 {"ok": true}` — the A6 corpus pins
/// `catalog.movie_delete.unknown`. `user_data` is deliberately left orphaned
/// (05-data-compat.md §1: never delete user state on weak evidence).
///
/// # Errors
///
/// A 422 for a non-integer id, or a 503.
pub fn movie_delete(state: &Catalog, movie_id: &str) -> Result<Value, Failure> {
    let movie_id = path_int("movie_id", movie_id)?;
    run(
        state,
        commands::MOVIE_DELETE,
        unfenced(serde_json::json!({ "movie_id": movie_id })),
    )?;
    Ok(ok_true())
}

/// `POST /api/library-passwords` (`main.py:795`).
///
/// An empty password **removes** the row (`set_library_password`), which is why the
/// command carries the password rather than a hash: hashing is storage-side policy
/// (`mt-auth`'s format), and the module never sees the stored value.
///
/// # Errors
///
/// A bare `400 {"detail":"Bad Request"}` when `media_root` is missing (Python raises
/// `HTTPException(status_code=400)` with no detail), a 422 for a non-object body, or a
/// 503.
pub fn library_passwords_save(state: &Catalog, body: &[u8]) -> Result<Value, Failure> {
    let body = parse_dict_body(body)?;
    let media_root = body.string("media_root").unwrap_or_default();
    if media_root.is_empty() {
        return Err(Failure::bad_request());
    }
    let password = body.string("password").unwrap_or_default();
    run(
        state,
        commands::LIBRARY_PASSWORDS_SET,
        unfenced(serde_json::json!({
            "media_root": media_root,
            "password": password,
        })),
    )?;
    Ok(ok_true())
}

/// `POST /api/categories` (`main.py:830`), with **DIFF-051**.
///
/// Python echoes the request dict with the new id appended (`data["id"] =
/// cur.lastrowid`), so the response is the *body* plus `id` in that order — the A6
/// corpus records `{"name":"语料分类","movie_ids":[1,2],"id":4}`. The id lands last
/// because `lastrowid` is assigned after the input dict was already built.
///
/// # DIFF-051
///
/// Python raises `KeyError("name")` → `500` when `name` is missing; the registry
/// approves a `400` with a detail string instead. The exact text is not pinned by any
/// corpus case (that case is the 500 being fixed), so it says what is wrong:
/// `"name required"`, in the style of `media_root required` / `folder required`.
///
/// # Errors
///
/// `400 name required` (DIFF-051), a 422 for a non-object body, or a 503.
pub fn categories_create(state: &Catalog, body: &[u8]) -> Result<Value, Failure> {
    let body = parse_dict_body(body)?;
    let name = required_name(&body)?;
    let movie_ids = body
        .get("movie_ids")
        .map(to_json)
        .unwrap_or_else(|| serde_json::json!([]));

    let outcome = run(
        state,
        commands::CATEGORIES_CREATE,
        unfenced(serde_json::json!({
            "name": name,
            "movie_ids": movie_ids,
        })),
    )?;
    let id = outcome
        .result
        .get("id")
        .and_then(serde_json::Value::as_i64)
        .ok_or_else(|| {
            tracing::error!(
                result = outcome.result.to_string().as_str(),
                "catalog.categories.create answered without an id"
            );
            Failure::internal()
        })?;
    Ok(echo_category(&body, id))
}

/// `PUT /api/categories/{cat_id}` (`main.py:835`), with **DIFF-051**.
///
/// The path id overrides any `id` in the body (`data["id"] = cat_id`), and the response
/// echoes the body with that id. A non-existent id is a `200` (the A6 corpus pins
/// `catalog.categories.update.unknown-id` → `{"name":"不存在","movie_ids":[],"id":999999}`).
///
/// # Errors
///
/// A 422 for a non-integer id or a non-object body, `400 name required` (DIFF-051), or
/// a 503.
pub fn categories_update(state: &Catalog, cat_id: &str, body: &[u8]) -> Result<Value, Failure> {
    let cat_id = path_int("cat_id", cat_id)?;
    let body = parse_dict_body(body)?;
    let name = required_name(&body)?;
    let movie_ids = body
        .get("movie_ids")
        .map(to_json)
        .unwrap_or_else(|| serde_json::json!([]));

    run(
        state,
        commands::CATEGORIES_UPDATE,
        unfenced(serde_json::json!({
            "id": cat_id,
            "name": name,
            "movie_ids": movie_ids,
        })),
    )?;
    Ok(echo_category(&body, cat_id))
}

/// `DELETE /api/categories/{cat_id}` (`main.py:841`).
///
/// Deleting a missing id is still `200 {"ok": true}`.
///
/// # Errors
///
/// A 422 for a non-integer id, or a 503.
pub fn categories_delete(state: &Catalog, cat_id: &str) -> Result<Value, Failure> {
    let cat_id = path_int("cat_id", cat_id)?;
    run(
        state,
        commands::CATEGORIES_DELETE,
        unfenced(serde_json::json!({ "id": cat_id })),
    )?;
    Ok(ok_true())
}

/// `POST /api/movies/{movie_id}/tags` (`main.py:849`).
///
/// An empty tag is a **bare** 400 (`HTTPException(status_code=400)` with no detail),
/// which the A6 corpus records as `{"detail":"Bad Request"}`.
///
/// # Errors
///
/// A 422 for a non-integer id or a non-object body, a bare 400 for an empty tag, or a
/// 503.
pub fn movie_tags_add(state: &Catalog, movie_id: &str, body: &[u8]) -> Result<Value, Failure> {
    let movie_id = path_int("movie_id", movie_id)?;
    let body = parse_dict_body(body)?;
    let tag = body.string("tag").unwrap_or_default();
    if tag.is_empty() {
        return Err(Failure::bad_request());
    }
    run(
        state,
        commands::TAGS_ADD,
        unfenced(serde_json::json!({ "movie_id": movie_id, "tag": tag })),
    )?;
    Ok(ok_true())
}

/// `DELETE /api/movies/{movie_id}/tags/{tag}` (`main.py:858`).
///
/// The tag arrives percent-decoded in the path segment (the frontend's
/// `encodeURIComponent` produced `%E8%AF%AD...`), and removal never touches
/// `user_data.played` (DIFF-018).
///
/// # Errors
///
/// A 422 for a non-integer id (a bad tag is a legal string, so it is never a 422), or a
/// 503.
pub fn movie_tags_remove(state: &Catalog, movie_id: &str, tag: &str) -> Result<Value, Failure> {
    let movie_id = path_int("movie_id", movie_id)?;
    run(
        state,
        commands::TAGS_REMOVE,
        unfenced(serde_json::json!({ "movie_id": movie_id, "tag": tag })),
    )?;
    Ok(ok_true())
}

/// `POST /api/review-queue/{movie_id}/approve` (`main.py:878`), with **DIFF-019**.
///
/// Python clears `pending_review` and `review_candidates` for the id
/// (`database.py:1503-1510`). DIFF-019 extends the *read* filter to specials; this
/// route approves one id the caller already saw in the queue, so its own filter is
/// irrelevant — but it carries `include_specials: false` anyway so that this command
/// and `catalog.review.clear` describe the same policy and a reviewer cannot misread
/// one as the other.
///
/// # Errors
///
/// A 422 for a non-integer id, or a 503.
pub fn review_queue_approve(state: &Catalog, movie_id: &str) -> Result<Value, Failure> {
    let movie_id = path_int("movie_id", movie_id)?;
    run(
        state,
        commands::REVIEW_APPROVE,
        unfenced(serde_json::json!({
            "movie_id": movie_id,
            "include_specials": false,
        })),
    )?;
    Ok(ok_true())
}

/// `POST /api/review-queue/clear` (`main.py:885`), with **DIFF-019**.
///
/// Python's statement has **no `WHERE`** (`database.py:1513-1518`), so it clears
/// specials too. DIFF-019's approved change is that the review queue "在 approve/clear
/// 时同样跳过特殊集", so the command carries `include_specials: false` — the one place
/// where the flag changes behaviour rather than restating it.
///
/// # Errors
///
/// A 503 when storaged is unreachable.
pub fn review_queue_clear(state: &Catalog) -> Result<Value, Failure> {
    run(
        state,
        commands::REVIEW_CLEAR,
        unfenced(serde_json::json!({ "include_specials": false })),
    )?;
    Ok(ok_true())
}

/// `{"ok": true}`.
fn ok_true() -> Value {
    Value::object([("ok", Value::Bool(true))])
}

/// Python truthiness for the values a request body can hold.
///
/// `false` for `null`, `false`, `0`, `0.0`, `""`, `[]` and `{}` — the seven falsy
/// constants, which is exactly the set `if fields[f]` / `bool(data.get(...))` cares
/// about.
fn is_falsy(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Null => true,
        serde_json::Value::Bool(flag) => !flag,
        serde_json::Value::Number(number) => number.as_f64().is_none_or(|value| value == 0.0),
        serde_json::Value::String(text) => text.is_empty(),
        serde_json::Value::Array(items) => items.is_empty(),
        serde_json::Value::Object(pairs) => pairs.is_empty(),
    }
}

/// `data["name"]` with DIFF-051's validation.
///
/// Python raises `KeyError` → `500` when the key is absent; the registry approves a
/// `400` with a detail string. An empty or non-string `name` is the same class of
/// client error, so it gets the same answer.
///
/// # Errors
///
/// `400 name required`.
fn required_name(body: &Body) -> Result<String, Failure> {
    match body.exact_string("name") {
        Some(name) if !name.is_empty() => Ok(name.to_owned()),
        _ => Err(Failure::text(400, "name required")),
    }
}

/// Python's `save_category` echo: the input dict plus `id`, in that order.
///
/// The order is observable (`{"name":…,"movie_ids":…,"id":…}`) and comes from how
/// `save_category` mutates the dict it was handed (`database.py:1146-1152`): the id is
/// assigned *after* the two input members were already present. A body without
/// `movie_ids` gets `[]`, because Python wrote an empty column and echoes the same.
fn echo_category(body: &Body, id: i64) -> Value {
    let mut pairs: Vec<(String, Value)> = Vec::new();
    if let Some(name) = body.get("name") {
        pairs.push(("name".to_owned(), name.clone()));
    }
    match body.get("movie_ids") {
        Some(movie_ids) => pairs.push(("movie_ids".to_owned(), movie_ids.clone())),
        None => pairs.push(("movie_ids".to_owned(), Value::Array(Vec::new()))),
    }
    // Any other member the caller sent is echoed after these two, matching Python's
    // `return data` (the dict already holds them).
    for (key, value) in body.pairs() {
        if matches!(key.as_str(), "name" | "movie_ids" | "id") {
            continue;
        }
        pairs.push((key.clone(), value.clone()));
    }
    pairs.push(("id".to_owned(), Value::Int(id)));
    Value::Object(pairs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_truthiness_matches_the_falsy_constants() {
        for falsy in [
            serde_json::json!(null),
            serde_json::json!(false),
            serde_json::json!(0),
            serde_json::json!(0.0),
            serde_json::json!(""),
            serde_json::json!([]),
            serde_json::json!({}),
        ] {
            assert!(is_falsy(&falsy), "{falsy} must be falsy");
        }
        for truthy in [
            serde_json::json!(true),
            serde_json::json!(1),
            serde_json::json!(-1),
            serde_json::json!("x"),
            serde_json::json!([0]),
            serde_json::json!({"a": 0}),
        ] {
            assert!(!is_falsy(&truthy), "{truthy} must be truthy");
        }
    }

    #[test]
    fn a_writer_less_module_answers_503_not_500() {
        let state = Catalog::empty();
        let failure = movie_tags_add(&state, "1", br#"{"tag":"x"}"#).expect_err("no writer");
        assert_eq!(failure.status().as_u16(), 503);
        assert_eq!(
            crate::http::compact_error(&failure.envelope()),
            "{\"detail\":\"存储服务暂不可用\",\"code\":\"storage_unavailable\"}"
        );
    }

    #[test]
    fn validation_runs_before_the_writer_is_touched() {
        // No writer is configured, so reaching it would be a 503; these answer their
        // validation error instead, which pins the order.
        let state = Catalog::empty();
        let cases: [(u16, Result<Value, Failure>); 6] = [
            (400, folder_edit(&state, br#"{"media_root":"/media"}"#)),
            (400, movie_tags_add(&state, "1", br#"{}"#)),
            (400, movie_edit(&state, "1", br#"{}"#)),
            (400, categories_create(&state, br#"{"movie_ids":[]}"#)),
            (400, library_settings_save(&state, br#"{"scraper":"auto"}"#)),
            (400, library_passwords_save(&state, br#"{}"#)),
        ];
        for (status, result) in cases {
            match result {
                Err(failure) => assert_eq!(
                    failure.status().as_u16(),
                    status,
                    "expected a {status} before the writer is reached"
                ),
                Ok(value) => panic!("expected a {status}, got {value:?}"),
            }
        }
    }

    #[test]
    fn a_non_object_body_is_a_422() {
        let state = Catalog::empty();
        match movie_edit(&state, "1", b"[]") {
            Err(Failure::Validation(entries)) => assert_eq!(entries[0].kind, "dict_type"),
            other => panic!("expected a 422, got {other:?}"),
        }
    }

    #[test]
    fn a_non_integer_path_id_is_a_422() {
        let state = Catalog::empty();
        match movie_delete(&state, "abc") {
            Err(Failure::Validation(entries)) => {
                assert_eq!(entries[0].loc, ["path", "movie_id"]);
            }
            other => panic!("expected a 422, got {other:?}"),
        }
    }
}
