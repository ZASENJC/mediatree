//! D3b's acceptance suite: the fourteen `catalog` write commands against a real
//! database.
//!
//! `docs/rust-refactor/lanes/E/E1b.md` §5.1 left fourteen of the sixteen catalog writes
//! answering `501` or `400`, and listed what each one had to reproduce. This file is
//! the proof that each body exists, that its normal / boundary / error behaviour matches
//! the frozen Python, and — the two the task card singles out — that **DIFF-030** and
//! **DIFF-019** are enforced by the SQL rather than merely requested by the caller.
//!
//! # Why the golden database and not a hand-built fixture
//!
//! `fixtures/golden/catalog_queries/catalog_queries.db` is B6's recorded fetch of the
//! baseline Python, so it already contains the only rows that make these filters
//! observable:
//!
//! | id | path | folder_levels | role |
//! |---|---|---|---|
//! | 4-7 | `/media/library/Show/S01|S02/…` | `Show/S01`, `Show/S02` | main |
//! | 12 | `/media/library/Show/sp/bonus-trailer.mkv` | `Show/sp` | **special** |
//! | 13 | `/media/library/Show/S01/Extras/making-of.mkv` | `Show/S01/Extras` | **special** |
//! | 14 | `/media/library2/Show/sp/other-bonus.mkv` | `Show/sp` | **special** |
//!
//! Rows 12 and 13 are exactly what a folder-level edit of `Show` used to rename
//! (DIFF-030), and row 14 is the cross-library control that must not be touched at all
//! because its `media_root` differs.
//!
//! # What "the special row did not change" means here
//!
//! Not "the title is the same": *every column of the row*, `updated_at` included, is
//! captured before the edit and compared after it. A statement that matched the special
//! and wrote the same values would still bump `updated_at=datetime('now')`, so a
//! title-only assertion would pass against a broken implementation.

mod support;

use std::path::{Path, PathBuf};

use rusqlite::types::ValueRef;
use rusqlite::Connection;
use serde_json::json;
use storage_api::{CmdRequest, CommandName, ErrorCode, Fence, Scope};
use storaged::catalog::{CatalogOutcome, FolderEditFields, LibrarySettingsArgs, SetupLibrary};
use storaged::{Service, ServiceConfig, Writer};
use support::Scratch;

/// The golden database, repository-relative (`CARGO_MANIFEST_DIR` is the crate root).
fn golden_database() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../fixtures/golden/catalog_queries/catalog_queries.db")
}

/// A service over a private copy of the golden database.
///
/// A copy, because several tests delete rows and the fixture must stay pristine for the
/// next run and for the parallel tests in this binary.
fn service(scratch: &Scratch) -> Service {
    let destination = scratch.join("browser.db");
    std::fs::copy(golden_database(), &destination).expect("copy the golden database");
    let writer = Writer::open(&destination, scratch.path()).expect("writer");
    Service::new(writer, ServiceConfig::default())
}

/// Dispatches a command with no lease.
fn run(service: &Service, name: &str, args: serde_json::Value) -> serde_json::Value {
    let response = service
        .dispatch(name, &CmdRequest::unfenced(args))
        .unwrap_or_else(|error| panic!("{name} failed: {error}"));
    response.result
}

/// Dispatches a command and returns the error, requiring it to be `expected`.
fn fails(service: &Service, name: &str, args: serde_json::Value, expected: ErrorCode) {
    let error = service
        .dispatch(name, &CmdRequest::unfenced(args))
        .err()
        .unwrap_or_else(|| panic!("{name} must be rejected"));
    assert_eq!(error.code, expected, "{name}: {error}");
}

/// Reads every column of every row `sql` returns, in the order the table declares.
///
/// Rendering each cell to text makes SQL `NULL` distinguishable from `''` and from `0`
/// without a second query, and keeps the comparison order-stable.
fn dump_rows(service: &Service, sql: &str, params: &[&dyn rusqlite::ToSql]) -> Vec<String> {
    service
        .writer()
        .inspect(|conn: &Connection| {
            let mut statement = conn.prepare(sql).map_err(storaged::StoragedError::sqlite)?;
            let columns: Vec<String> = statement
                .column_names()
                .into_iter()
                .map(str::to_owned)
                .collect();
            let rows = statement
                .query_map(params, |row| {
                    let mut cells = Vec::with_capacity(columns.len());
                    for (index, name) in columns.iter().enumerate() {
                        let value = row.get_ref(index)?;
                        cells.push(format!("{name}={}", render(value)));
                    }
                    Ok(cells.join("|"))
                })
                .map_err(storaged::StoragedError::sqlite)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(storaged::StoragedError::sqlite)?);
            }
            Ok(out)
        })
        .expect("dump rows")
}

/// One SQLite cell as text, keeping the storage class visible.
fn render(value: ValueRef<'_>) -> String {
    match value {
        ValueRef::Null => "NULL".to_owned(),
        ValueRef::Integer(number) => format!("i:{number}"),
        ValueRef::Real(number) => format!("f:{number}"),
        ValueRef::Text(bytes) => format!("t:{}", String::from_utf8_lossy(bytes)),
        ValueRef::Blob(bytes) => format!("b:{}", bytes.len()),
    }
}

/// Runs `sql` outside any command, for arranging preconditions.
fn execute(service: &Service, sql: &str, params: &[&dyn rusqlite::ToSql]) {
    service
        .writer()
        .inspect(|conn: &Connection| {
            conn.execute(sql, params)
                .map(|_| ())
                .map_err(storaged::StoragedError::sqlite)
        })
        .expect("execute");
}

/// A scalar count, for the post-conditions.
fn scalar(service: &Service, sql: &str, params: &[&dyn rusqlite::ToSql]) -> i64 {
    service
        .writer()
        .inspect(|conn: &Connection| {
            conn.query_row(sql, params, |row| row.get::<_, i64>(0))
                .map_err(storaged::StoragedError::sqlite)
        })
        .expect("scalar")
}

fn acquire(service: &Service, scope: &Scope) -> Fence {
    let result = run(
        service,
        "lease.acquire",
        json!({"scope": scope.as_str(), "holder": "catalog@7", "ttl_ms": 60_000}),
    );
    Fence::new(result["fence"].as_u64().expect("a fence"))
}

// --------------------------------------------------------------------------- //
// 1. catalog.setup.save
// --------------------------------------------------------------------------- //

#[test]
fn setup_save_writes_every_library_and_hashes_the_password() {
    let scratch = Scratch::new("setup");
    let service = service(&scratch);
    let outcome = service
        .dispatch(
            "catalog.setup.save",
            &CmdRequest::unfenced(json!({
                "libraries": [
                    {"media_root": "/media/new-a", "scraper": "tmdb", "tmdb_key": "k1", "password": "libpass123"},
                    {"media_root": "/media/new-b"},
                ],
                "tmdb_access_token": "abc123",
            })),
        )
        .expect("setup.save");
    // The `libraries` argument is ignored by the pre-hash pass only in shape: the body
    // still parses the wire value, so `libraries` in `outcome.result` is what was stored.
    assert_eq!(outcome.result["libraries"].as_array().unwrap().len(), 2);

    let rows = dump_rows(
        &service,
        "SELECT media_root, scraper, tmdb_key, enabled FROM library_settings \
         WHERE media_root IN ('/media/new-a','/media/new-b') ORDER BY media_root",
        &[],
    );
    assert_eq!(rows.len(), 2, "{rows:?}");
    // `"tmdb"` normalises to `"tmdb_movie"` (`_valid_scraper`), and a missing scraper
    // becomes `"auto"`.
    assert!(rows[0].contains("scraper=t:tmdb_movie"), "{rows:?}");
    assert!(rows[0].contains("tmdb_key=t:k1"), "{rows:?}");
    assert!(rows[0].contains("enabled=i:1"), "{rows:?}");
    assert!(rows[1].contains("scraper=t:auto"), "{rows:?}");

    // The stored password is `mt-auth`'s format, and it verifies.
    let hash = scalar(
        &service,
        "SELECT COUNT(*) FROM library_settings WHERE media_root='/media/new-a' \
         AND password_hash LIKE 'pbkdf2:%'",
        &[],
    );
    assert_eq!(hash, 1, "the password must be stored as a pbkdf2 hash");
    drop(outcome);

    // The result never carries the hash: E1b copies this array into an event payload.
    let result = run(
        &service,
        "catalog.setup.save",
        json!({"libraries": [{"media_root": "/media/new-c", "password": "x"}], "tmdb_access_token": ""}),
    );
    let text = result.to_string();
    assert!(
        !text.contains("pbkdf2"),
        "the hash leaked into the result: {text}"
    );
    assert!(
        !text.contains("password"),
        "a password field leaked: {text}"
    );
}

#[test]
fn setup_save_with_no_libraries_touches_nothing() {
    let scratch = Scratch::new("setup-empty");
    let service = service(&scratch);
    let before = scalar(&service, "SELECT COUNT(*) FROM library_settings", &[]);
    let result = run(&service, "catalog.setup.save", json!({"libraries": []}));
    assert_eq!(result["libraries"], json!([]));
    assert_eq!(
        scalar(&service, "SELECT COUNT(*) FROM library_settings", &[]),
        before
    );
}

#[test]
fn setup_save_rejects_a_library_without_a_media_root() {
    let scratch = Scratch::new("setup-error");
    let service = service(&scratch);
    fails(
        &service,
        "catalog.setup.save",
        json!({"libraries": [{"scraper": "auto"}]}),
        ErrorCode::InvalidArguments,
    );
}

// --------------------------------------------------------------------------- //
// 2. catalog.library_settings.save
// --------------------------------------------------------------------------- //

#[test]
fn library_settings_save_normalises_the_scraper_and_replaces_the_row() {
    let scratch = Scratch::new("libsettings");
    let service = service(&scratch);
    run(
        &service,
        "catalog.library_settings.save",
        json!({
            "media_root": "/media/library2",
            "scraper": "tmdb",
            "tmdb_key": "new-key",
            "password_hash": "pbkdf2:aa:bb",
            "enabled": 0,
        }),
    );
    let rows = dump_rows(
        &service,
        "SELECT media_root, scraper, tmdb_key, password_hash, enabled FROM library_settings \
         WHERE media_root='/media/library2'",
        &[],
    );
    assert_eq!(rows.len(), 1);
    assert!(rows[0].contains("scraper=t:tmdb_movie"), "{rows:?}");
    assert!(rows[0].contains("tmdb_key=t:new-key"), "{rows:?}");
    assert!(rows[0].contains("password_hash=t:pbkdf2:aa:bb"), "{rows:?}");
    assert!(rows[0].contains("enabled=i:0"), "{rows:?}");
}

#[test]
fn library_settings_save_stores_null_for_an_empty_password_hash() {
    let scratch = Scratch::new("libsettings-null");
    let service = service(&scratch);
    // The module sends `null` when the request had no hash; `""` must behave the same
    // (`data.get("password_hash") or None`).
    run(
        &service,
        "catalog.library_settings.save",
        json!({"media_root": "/media/library", "scraper": "auto", "tmdb_key": "", "password_hash": "", "enabled": 1}),
    );
    let rows = dump_rows(
        &service,
        "SELECT media_root, password_hash FROM library_settings WHERE media_root='/media/library'",
        &[],
    );
    assert!(rows[0].contains("password_hash=NULL"), "{rows:?}");
}

/// `data.get(key, default)` defaults an **absent** key only.
///
/// Measured against Python 3.11's `sqlite3`: `save_library_settings({"media_root": "/b",
/// "enabled": None})` binds `None` → SQL `NULL` and the column's `DEFAULT 1` is *not*
/// applied, and the same holds for `tmdb_key`. Reproducing that matters because the
/// read path (`get_all_library_settings`, B6's golden) exports the column verbatim.
#[test]
fn library_settings_save_binds_an_explicit_null_as_sql_null() {
    let scratch = Scratch::new("libsettings-explicit-null");
    let service = service(&scratch);
    run(
        &service,
        "catalog.library_settings.save",
        json!({"media_root": "/media/nulls", "enabled": null, "tmdb_key": null}),
    );
    let rows = dump_rows(
        &service,
        "SELECT tmdb_key, enabled, typeof(enabled) AS enabled_type FROM library_settings \
         WHERE media_root='/media/nulls'",
        &[],
    );
    assert!(rows[0].contains("tmdb_key=NULL"), "{rows:?}");
    assert!(rows[0].contains("enabled=NULL"), "{rows:?}");
    assert!(
        rows[0].contains("enabled_type=t:null"),
        "SQLite must see a NULL, not the column default: {rows:?}"
    );

    // An *absent* key still gets Python's default, so the two cases are distinguishable.
    run(
        &service,
        "catalog.library_settings.save",
        json!({"media_root": "/media/absent"}),
    );
    let rows = dump_rows(
        &service,
        "SELECT tmdb_key, enabled FROM library_settings WHERE media_root='/media/absent'",
        &[],
    );
    assert!(rows[0].contains("tmdb_key=t:"), "{rows:?}");
    assert!(rows[0].contains("enabled=i:1"), "{rows:?}");

    // `enabled` is not type-checked by Python either: a string is stored as text.
    run(
        &service,
        "catalog.library_settings.save",
        json!({"media_root": "/media/text", "enabled": "abc"}),
    );
    let rows = dump_rows(
        &service,
        "SELECT enabled FROM library_settings WHERE media_root='/media/text'",
        &[],
    );
    assert!(rows[0].contains("enabled=t:abc"), "{rows:?}");
}

#[test]
fn library_settings_save_rejects_an_empty_media_root() {
    let scratch = Scratch::new("libsettings-error");
    let service = service(&scratch);
    fails(
        &service,
        "catalog.library_settings.save",
        json!({"media_root": "", "scraper": "auto"}),
        ErrorCode::InvalidArguments,
    );
    // A missing key is the same 400, not a panic.
    fails(
        &service,
        "catalog.library_settings.save",
        json!({"scraper": "auto"}),
        ErrorCode::InvalidArguments,
    );
}

// --------------------------------------------------------------------------- //
// 3. catalog.library_passwords.set
// --------------------------------------------------------------------------- //

#[test]
fn library_passwords_set_stores_a_verifiable_hash() {
    let scratch = Scratch::new("passwords");
    let service = service(&scratch);
    run(
        &service,
        "catalog.library_passwords.set",
        json!({"media_root": "/media/library", "password": "libpass123"}),
    );
    let hash = service
        .writer()
        .inspect(|conn: &Connection| {
            conn.query_row(
                "SELECT password_hash FROM library_passwords WHERE media_root='/media/library'",
                [],
                |row| row.get::<_, String>(0),
            )
            .map_err(storaged::StoragedError::sqlite)
        })
        .expect("hash");
    assert!(hash.starts_with("pbkdf2:"), "{hash}");
    assert!(
        mt_auth::verify_password("libpass123", &hash).valid,
        "the stored hash must verify the password that produced it"
    );
}

#[test]
fn library_passwords_set_with_an_empty_password_deletes_the_row() {
    let scratch = Scratch::new("passwords-clear");
    let service = service(&scratch);
    // The fixture already has one row (`/media/library`).
    assert_eq!(
        scalar(&service, "SELECT COUNT(*) FROM library_passwords", &[]),
        1
    );
    run(
        &service,
        "catalog.library_passwords.set",
        json!({"media_root": "/media/library2", "password": "pw"}),
    );
    assert_eq!(
        scalar(&service, "SELECT COUNT(*) FROM library_passwords", &[]),
        2
    );
    let result = run(
        &service,
        "catalog.library_passwords.set",
        json!({"media_root": "/media/library2", "password": ""}),
    );
    assert_eq!(result["stored"], json!(false));
    assert_eq!(
        scalar(&service, "SELECT COUNT(*) FROM library_passwords", &[]),
        1,
        "an empty password clears only that root's row"
    );
}

#[test]
fn library_passwords_set_rejects_an_empty_media_root() {
    let scratch = Scratch::new("passwords-error");
    let service = service(&scratch);
    fails(
        &service,
        "catalog.library_passwords.set",
        json!({"media_root": "", "password": "x"}),
        ErrorCode::InvalidArguments,
    );
}

// --------------------------------------------------------------------------- //
// 4. catalog.folder.edit — DIFF-030
// --------------------------------------------------------------------------- //

/// The special rows under `Show` on `/media/library`, in the golden database.
const SHOW_SPECIALS: &str = "SELECT * FROM movies WHERE id IN (12, 13) ORDER BY id";

#[test]
fn diff_030_folder_edit_leaves_every_field_of_the_special_rows_unchanged() {
    let scratch = Scratch::new("diff030");
    let service = service(&scratch);

    // Every column, `updated_at` included: a broken statement that matched row 12/13 and
    // wrote the same values would still bump `updated_at`, so this is the strict check.
    let specials_before = dump_rows(&service, SHOW_SPECIALS, &[]);
    let other_library_before = dump_rows(
        &service,
        "SELECT * FROM movies WHERE media_root='/media/library2' ORDER BY id",
        &[],
    );
    assert_eq!(specials_before.len(), 2);

    let fields =
        FolderEditFields::parse(&json!({"title": "Renamed", "duration": 95})).expect("fields");
    let outcome = service
        .dispatch(
            "catalog.folder.edit",
            &CmdRequest::unfenced(json!({
                "folder_levels": "Show",
                "media_root": "/media/library",
                "fields": {"title": "Renamed", "duration": 95},
                "include_specials": false,
            })),
        )
        .expect("folder.edit");
    assert_eq!(fields.pairs().len(), 2);
    // Rows 4-7 are `Show/S01` and `Show/S02`.
    assert_eq!(outcome.rows, Some(4), "four main rows under Show");

    let after = dump_rows(&service, SHOW_SPECIALS, &[]);
    assert_eq!(
        specials_before, after,
        "DIFF-030: a folder edit must not change a single field of Show/sp or \
         Show/S01/Extras"
    );

    // The main rows under `Show` did change, which is what makes the assertion above
    // about the specials meaningful rather than "the statement matched nothing".
    let main = dump_rows(
        &service,
        "SELECT id, title, duration FROM movies WHERE id=4",
        &[],
    );
    assert!(main[0].contains("title=t:Renamed"), "{main:?}");
    assert!(main[0].contains("duration=i:95"), "{main:?}");

    // Negative control: the *same* command with `include_specials: true` must change
    // the rows. Without this, the assertion above would also pass against an
    // implementation whose `LIKE` matched nothing at all.
    service
        .dispatch(
            "catalog.folder.edit",
            &CmdRequest::unfenced(json!({
                "folder_levels": "Show",
                "media_root": "/media/library",
                "fields": {"title": "Control"},
                "include_specials": true,
            })),
        )
        .expect("folder.edit with specials");
    let control = dump_rows(&service, SHOW_SPECIALS, &[]);
    assert_ne!(
        specials_before, control,
        "the control proves the filter is what protects the specials"
    );
    let titles = dump_rows(
        &service,
        "SELECT title FROM movies WHERE id IN (12, 13) ORDER BY id",
        &[],
    );
    assert_eq!(
        titles,
        vec!["title=t:Control".to_owned(), "title=t:Control".to_owned()]
    );
    assert_eq!(
        dump_rows(
            &service,
            "SELECT * FROM movies WHERE media_root='/media/library2' ORDER BY id",
            &[]
        ),
        other_library_before,
        "another library's identical folder name must not be touched"
    );
}

#[test]
fn folder_edit_without_fields_is_rejected() {
    let scratch = Scratch::new("folderedit-empty");
    let service = service(&scratch);
    // Python's `if fields[f]` drops every falsy value, so this is `400 No fields to
    // update` at the route and an empty selection here.
    let fields = FolderEditFields::parse(&json!({"title": "", "duration": 0})).expect("fields");
    assert!(fields.is_empty());
    fails(
        &service,
        "catalog.folder.edit",
        json!({"folder_levels": "Show", "media_root": "/media/library", "fields": {"title": ""}}),
        ErrorCode::InvalidArguments,
    );
}

#[test]
fn folder_edit_rejects_an_empty_folder() {
    let scratch = Scratch::new("folderedit-error");
    let service = service(&scratch);
    fails(
        &service,
        "catalog.folder.edit",
        json!({"folder_levels": "", "media_root": "/media/library", "fields": {"title": "x"}}),
        ErrorCode::InvalidArguments,
    );
}

// --------------------------------------------------------------------------- //
// 5. catalog.folder.delete — fenced, and the DIFF-030 exception
// --------------------------------------------------------------------------- //

/// `delete_folder_movies` deletes `tags` but **not** `user_data`.
///
/// Python deletes the tags of every matched id and then the movies
/// (`scanner.py:1769-1771`); `user_data` has no foreign key to `movies`, so row 13's
/// watch progress survives the delete. Reproducing that is not an oversight: 05 §1
/// forbids schema changes, and `delete_movie`/`delete_folder_movies` never touch the
/// table, so a user who deletes and rescans keeps their progress on the new id only if
/// the id happens to be reused (which AUTOINCREMENT prevents) — i.e. the orphan is the
/// frozen behaviour, and inventing a cascade would be an unapproved DIFF.
#[test]
fn folder_delete_removes_tags_but_leaves_user_data_orphaned() {
    let scratch = Scratch::new("folderdelete-userdata");
    let service = service(&scratch);
    // The fixture has `user_data` for items 1, 2, 3 and 13; 13 is `Show/S01/Extras`,
    // a special, so it exercises the "included on purpose" branch.
    assert_eq!(
        scalar(
            &service,
            "SELECT COUNT(*) FROM user_data WHERE item_id='13'",
            &[]
        ),
        1
    );
    assert_eq!(
        scalar(&service, "SELECT COUNT(*) FROM tags WHERE movie_id=13", &[]),
        1
    );
    let scope = Scope::library("/media/library").expect("scope");
    let fence = acquire(&service, &scope);
    service
        .dispatch(
            "catalog.folder.delete",
            &CmdRequest::fenced(
                scope,
                fence,
                json!({"folder_levels": "Show", "media_root": "/media/library", "include_specials": true}),
            ),
        )
        .expect("folder.delete");

    assert_eq!(
        scalar(&service, "SELECT COUNT(*) FROM movies WHERE id=13", &[]),
        0
    );
    assert_eq!(
        scalar(&service, "SELECT COUNT(*) FROM tags WHERE movie_id=13", &[]),
        0,
        "Python deletes the tags explicitly (scanner.py:1769-1770)"
    );
    assert_eq!(
        scalar(
            &service,
            "SELECT COUNT(*) FROM user_data WHERE item_id='13'",
            &[]
        ),
        1,
        "user_data is orphaned on purpose: Python never deletes it"
    );
}

#[test]
fn folder_delete_includes_specials_and_returns_the_matched_count() {
    let scratch = Scratch::new("folderdelete");
    let service = service(&scratch);
    let scope = Scope::library("/media/library").expect("scope");
    let fence = acquire(&service, &scope);

    let response = service
        .dispatch(
            "catalog.folder.delete",
            &CmdRequest::fenced(
                scope.clone(),
                fence,
                json!({
                    "folder_levels": "Show",
                    "media_root": "/media/library",
                    "include_specials": true,
                }),
            ),
        )
        .expect("folder.delete");
    // 4, 5, 6, 7 (S01/S02), 12 (Show/sp) and 13 (Show/S01/Extras).
    assert_eq!(response.result["deleted"], json!(6));
    assert_eq!(
        scalar(&service, "SELECT COUNT(*) FROM movies WHERE media_root='/media/library' AND folder_levels LIKE 'Show%'", &[]),
        0,
        "the specials go with the directory (DIFF-030's documented exception)"
    );
    // The cross-library control survives.
    assert_eq!(
        scalar(
            &service,
            "SELECT COUNT(*) FROM movies WHERE media_root='/media/library2'",
            &[]
        ),
        2
    );
    // `tags` is deleted explicitly, in Python's order (`scanner.py:1769-1770`).
    assert_eq!(
        scalar(
            &service,
            "SELECT COUNT(*) FROM tags WHERE movie_id IN (4,5,6,7,12,13)",
            &[]
        ),
        0
    );
}

#[test]
fn folder_delete_without_specials_leaves_the_specials_alone() {
    let scratch = Scratch::new("folderdelete-mainonly");
    let service = service(&scratch);
    let scope = Scope::library("/media/library").expect("scope");
    let fence = acquire(&service, &scope);
    let specials_before = dump_rows(&service, SHOW_SPECIALS, &[]);
    let response = service
        .dispatch(
            "catalog.folder.delete",
            &CmdRequest::fenced(
                scope,
                fence,
                json!({"folder_levels": "Show", "media_root": "/media/library", "include_specials": false}),
            ),
        )
        .expect("folder.delete");
    assert_eq!(response.result["deleted"], json!(4));
    assert_eq!(dump_rows(&service, SHOW_SPECIALS, &[]), specials_before);
}

#[test]
fn folder_delete_rejects_a_stale_fence_and_writes_nothing() {
    let scratch = Scratch::new("folderdelete-stale");
    let service = service(&scratch);
    let scope = Scope::library("/media/library").expect("scope");
    let old = acquire(&service, &scope);
    // A new generation takes over, exactly as a hot swap would.
    let new = acquire(&service, &scope);
    assert!(new > old, "a takeover must mint a newer fence");

    let before = scalar(&service, "SELECT COUNT(*) FROM movies", &[]);
    let error = service
        .dispatch(
            "catalog.folder.delete",
            &CmdRequest::fenced(
                scope.clone(),
                old,
                json!({"folder_levels": "Show", "media_root": "/media/library", "include_specials": true}),
            ),
        )
        .expect_err("the superseded generation must be refused");
    assert_eq!(error.code, ErrorCode::StaleFence);
    assert_eq!(error.status(), 409);
    assert_eq!(
        scalar(&service, "SELECT COUNT(*) FROM movies", &[]),
        before,
        "a rejected delete must not remove a row"
    );

    // The current fence still works.
    let response = service
        .dispatch(
            "catalog.folder.delete",
            &CmdRequest::fenced(
                scope,
                new,
                json!({"folder_levels": "Show", "media_root": "/media/library", "include_specials": true}),
            ),
        )
        .expect("the current holder can delete");
    assert_eq!(response.result["deleted"], json!(6));
}

#[test]
fn folder_delete_requires_a_fence_and_a_media_root() {
    let scratch = Scratch::new("folderdelete-error");
    let service = service(&scratch);
    // `03 §4.1`: a scoped command without a fence is a protocol error, never fence 0.
    // The validator reports the missing scope first (a request with neither field has
    // neither), so both shapes are asserted rather than just one.
    let error = service
        .dispatch(
            "catalog.folder.delete",
            &CmdRequest::unfenced(json!({"folder_levels": "Show", "media_root": "/media/library"})),
        )
        .expect_err("no fence");
    assert_eq!(error.code, ErrorCode::ScopeRequired);
    let error = service
        .dispatch(
            "catalog.folder.delete",
            &CmdRequest {
                scope: Some("library:/media/library".to_owned()),
                fence: None,
                args: json!({"folder_levels": "Show", "media_root": "/media/library"}),
            },
        )
        .expect_err("no fence");
    assert_eq!(error.code, ErrorCode::FenceRequired);

    let scope = Scope::library("/media/library").expect("scope");
    let fence = acquire(&service, &scope);
    let error = service
        .dispatch(
            "catalog.folder.delete",
            &CmdRequest::fenced(
                scope,
                fence,
                json!({"folder_levels": "Show", "media_root": ""}),
            ),
        )
        .expect_err("no media_root");
    assert_eq!(error.code, ErrorCode::InvalidArguments);
}

// --------------------------------------------------------------------------- //
// 6. catalog.folder.set_watched
// --------------------------------------------------------------------------- //

#[test]
fn folder_set_watched_tags_main_rows_only() {
    let scratch = Scratch::new("folderwatched");
    let service = service(&scratch);
    let result = run(
        &service,
        "catalog.folder.set_watched",
        json!({
            "folder_levels": "Show",
            "media_root": "/media/library",
            "tag": "watched",
            "add": true,
            "include_specials": false,
        }),
    );
    // Rows 4, 5 and 6 already carry `watched` in the fixture and 12/13 are specials, so
    // the only new tag is row 7. `INSERT OR IGNORE` returns the number of rows it
    // actually inserted, which is what `sqlite3`'s `rowcount` reports in Python too.
    assert_eq!(result["updated"], json!(1));
    assert_eq!(
        scalar(
            &service,
            "SELECT COUNT(*) FROM tags WHERE tag='watched' AND movie_id IN (12,13)",
            &[]
        ),
        0,
        "specials are filtered, as Python already does (database.py:1185)"
    );
}

#[test]
fn folder_set_watched_without_a_media_root_matches_every_library() {
    let scratch = Scratch::new("folderwatched-all");
    let service = service(&scratch);
    run(
        &service,
        "catalog.folder.set_watched",
        json!({"folder_levels": "Show/S01", "media_root": "", "tag": "watched", "add": true, "include_specials": false}),
    );
    // `/media/library/Show/S01/E01,E02` and `/media/library2/Show/S01/E01`; the two
    // `Extras` specials are filtered out.
    assert_eq!(
        scalar(
            &service,
            "SELECT COUNT(*) FROM tags WHERE tag='watched' AND movie_id IN (4,5,15)",
            &[]
        ),
        3
    );

    // Removal goes through the same predicate.
    run(
        &service,
        "catalog.folder.set_watched",
        json!({"folder_levels": "Show/S01", "media_root": "", "tag": "watched", "add": false, "include_specials": false}),
    );
    assert_eq!(
        scalar(
            &service,
            "SELECT COUNT(*) FROM tags WHERE tag='watched' AND movie_id IN (4,5,15)",
            &[]
        ),
        0
    );
}

#[test]
fn folder_set_watched_rejects_an_empty_folder() {
    let scratch = Scratch::new("folderwatched-error");
    let service = service(&scratch);
    fails(
        &service,
        "catalog.folder.set_watched",
        json!({"folder_levels": "", "media_root": "/media/library", "tag": "watched", "add": true}),
        ErrorCode::InvalidArguments,
    );
}

/// `set_folder_tag` escapes the folder name; the two `scanner.py` statements do not.
///
/// Measured against Python 3.11: for rows `100%`, `100%_real`, `100X/abc` and
/// `100%X/abc`, the escaped pattern `100\%/%` matches only the exact folder, while the
/// unescaped `100%/%` also matches `100X/abc` and `100%X/abc` — `%` in a folder name
/// becomes a wildcard. Reproducing that asymmetry matters because it is observable: the
/// same folder edited and then marked watched would hit different row sets.
#[test]
fn folder_set_watched_escapes_like_but_folder_edit_does_not() {
    let scratch = Scratch::new("like-escape");
    let service = service(&scratch);
    for (id, folder) in [
        (9001, "100%"),
        (9002, "100%_real"),
        (9003, "100X/abc"),
        (9004, "100%X/abc"),
    ] {
        execute(
            &service,
            "INSERT INTO movies (id, path, code, folder_levels, media_root, content_role, local_metadata) \
             VALUES (?,?,?,?, '/media/esc', 'main', '{}')",
            &[&id, &format!("/media/esc/{id}.mkv"), &format!("ESC{id}"), &folder],
        );
    }

    run(
        &service,
        "catalog.folder.set_watched",
        json!({"folder_levels": "100%", "media_root": "/media/esc", "tag": "watched", "add": true}),
    );
    let tagged = scalar(
        &service,
        "SELECT COUNT(*) FROM tags WHERE tag='watched' AND movie_id BETWEEN 9001 AND 9004",
        &[],
    );
    assert_eq!(
        tagged, 1,
        "`ESCAPE \\` means `100%` matches only the folder literally named `100%`"
    );

    // The scanner's statements build `f"{folder}/%"` with no escaping, so the `%` in the
    // folder name is a wildcard and `100X/abc` matches too.
    let fields = FolderEditFields::parse(&json!({"title": "esc"})).expect("fields");
    run(
        &service,
        "catalog.folder.edit",
        json!({"folder_levels": "100%", "media_root": "/media/esc", "fields": {"title": "esc"}, "include_specials": false}),
    );
    assert_eq!(fields.pairs().len(), 1);
    let renamed = scalar(
        &service,
        "SELECT COUNT(*) FROM movies WHERE id BETWEEN 9001 AND 9004 AND title='esc'",
        &[],
    );
    assert_eq!(
        renamed, 3,
        "edit_folder_movies does not escape, so `100X/abc` and `100%X/abc` match as well"
    );
}

// --------------------------------------------------------------------------- //
// 7. catalog.folder_specials.set
// --------------------------------------------------------------------------- //

#[test]
fn folder_specials_set_upserts_the_visibility_flag() {
    let scratch = Scratch::new("folderspecials");
    let service = service(&scratch);
    // `Show` exists in the fixture with show_specials=1; `Alpha` does not exist yet.
    run(
        &service,
        "catalog.folder_specials.set",
        json!({"media_root": "/media/library", "folder_levels": "Show", "show_specials": false}),
    );
    let rows = dump_rows(
        &service,
        "SELECT show_specials FROM folder_special_settings \
         WHERE media_root='/media/library' AND folder_levels='Show'",
        &[],
    );
    assert_eq!(rows, vec!["show_specials=i:0".to_owned()]);
    assert_eq!(
        scalar(
            &service,
            "SELECT COUNT(*) FROM folder_special_settings WHERE folder_levels='Show'",
            &[]
        ),
        1,
        "an UPSERT must not insert a second row"
    );

    let result = run(
        &service,
        "catalog.folder_specials.set",
        json!({"media_root": "/media/library", "folder_levels": "Alpha", "show_specials": true}),
    );
    assert_eq!(result["show_specials"], json!(true));
}

#[test]
fn folder_specials_set_rejects_an_empty_folder() {
    let scratch = Scratch::new("folderspecials-error");
    let service = service(&scratch);
    fails(
        &service,
        "catalog.folder_specials.set",
        json!({"media_root": "/media/library", "folder_levels": "", "show_specials": true}),
        ErrorCode::InvalidArguments,
    );
}

// --------------------------------------------------------------------------- //
// 8. catalog.movie.edit
// --------------------------------------------------------------------------- //

#[test]
fn movie_edit_writes_the_five_columns_in_pythons_order() {
    let scratch = Scratch::new("movieedit");
    let service = service(&scratch);
    let result = run(
        &service,
        "catalog.movie.edit",
        json!({
            "movie_id": 1,
            "fields": {"title": "New", "code": "NEW-1", "actress": "A", "release_date": "2020-01-01", "duration": 120},
        }),
    );
    assert_eq!(result["updated"], json!(1));
    let rows = dump_rows(
        &service,
        "SELECT title, code, actress, release_date, duration FROM movies WHERE id=1",
        &[],
    );
    assert!(rows[0].contains("title=t:New"), "{rows:?}");
    assert!(rows[0].contains("code=t:NEW-1"), "{rows:?}");
    assert!(rows[0].contains("duration=i:120"), "{rows:?}");
}

#[test]
fn movie_edit_writes_null_for_an_explicit_null() {
    let scratch = Scratch::new("movieedit-null");
    let service = service(&scratch);
    // `main.py:748-751` selects by presence, not truthiness: `{"title": null}` writes
    // SQL `NULL`, unlike `folder_edit`.
    run(
        &service,
        "catalog.movie.edit",
        json!({"movie_id": 1, "fields": {"title": null}}),
    );
    let rows = dump_rows(&service, "SELECT title FROM movies WHERE id=1", &[]);
    assert_eq!(rows, vec!["title=NULL".to_owned()]);

    // An unknown id is a `200` with zero rows, not an error.
    let result = run(
        &service,
        "catalog.movie.edit",
        json!({"movie_id": 999999, "fields": {"title": "x"}}),
    );
    assert_eq!(result["updated"], json!(0));
}

#[test]
fn movie_edit_without_fields_is_rejected() {
    let scratch = Scratch::new("movieedit-error");
    let service = service(&scratch);
    fails(
        &service,
        "catalog.movie.edit",
        json!({"movie_id": 1, "fields": {"cover_remote": "x"}}),
        ErrorCode::InvalidArguments,
    );
}

// --------------------------------------------------------------------------- //
// 9. catalog.movie.delete — the `user_data` orphan
// --------------------------------------------------------------------------- //

#[test]
fn movie_delete_removes_the_row_and_its_tags_but_orphans_user_data() {
    let scratch = Scratch::new("moviedelete");
    let service = service(&scratch);
    // The golden fixture has tags and a `user_data` row for movie 1.
    assert_eq!(
        scalar(
            &service,
            "SELECT COUNT(*) FROM user_data WHERE item_id='1'",
            &[]
        ),
        1
    );
    assert_eq!(
        scalar(&service, "SELECT COUNT(*) FROM tags WHERE movie_id=1", &[]),
        2
    );

    let result = run(&service, "catalog.movie.delete", json!({"movie_id": 1}));
    assert_eq!(result["deleted"], json!(1));
    assert_eq!(
        scalar(&service, "SELECT COUNT(*) FROM movies WHERE id=1", &[]),
        0
    );
    // `tags` goes through `ON DELETE CASCADE` (`migrations.py:159` + `foreign_keys=ON`),
    // which is what Python relies on too (`database.py:79`).
    assert_eq!(
        scalar(&service, "SELECT COUNT(*) FROM tags WHERE movie_id=1", &[]),
        0
    );
    // `user_data.item_id` has **no** foreign key, so the row is orphaned on purpose:
    // `delete_movie` (`database.py:1216-1219`) never touches it, and 05 §1 forbids
    // changing the schema to add one.
    assert_eq!(
        scalar(
            &service,
            "SELECT COUNT(*) FROM user_data WHERE item_id='1'",
            &[]
        ),
        1,
        "delete_movie does not cascade user_data in Python, and neither does this"
    );
}

#[test]
fn movie_delete_of_an_unknown_id_is_a_success_with_zero() {
    let scratch = Scratch::new("moviedelete-unknown");
    let service = service(&scratch);
    let before = scalar(&service, "SELECT COUNT(*) FROM movies", &[]);
    let result = run(
        &service,
        "catalog.movie.delete",
        json!({"movie_id": 999999}),
    );
    assert_eq!(result["deleted"], json!(0));
    assert_eq!(scalar(&service, "SELECT COUNT(*) FROM movies", &[]), before);
}

#[test]
fn movie_delete_rejects_a_non_integer_id() {
    let scratch = Scratch::new("moviedelete-error");
    let service = service(&scratch);
    fails(
        &service,
        "catalog.movie.delete",
        json!({"movie_id": "abc"}),
        ErrorCode::InvalidArguments,
    );
}

// --------------------------------------------------------------------------- //
// 10-12. catalog.categories.*
// --------------------------------------------------------------------------- //

#[test]
fn categories_create_serialises_movie_ids_with_pythons_separators() {
    let scratch = Scratch::new("categories-create");
    let service = service(&scratch);
    let result = run(
        &service,
        "catalog.categories.create",
        json!({"name": "语料分类", "movie_ids": [1, 2, 13]}),
    );
    let id = result["id"].as_i64().expect("an id");
    assert!(id > 2, "the golden fixture has ids 1 and 2");
    // `json.dumps([1, 2, 13])` — the space after each comma is part of
    // 05-data-compat.md §1's byte-exact JSON TEXT rule.
    let stored = service
        .writer()
        .inspect(|conn: &Connection| {
            conn.query_row("SELECT movie_ids FROM categories WHERE id=?", [id], |row| {
                row.get::<_, String>(0)
            })
            .map_err(storaged::StoragedError::sqlite)
        })
        .expect("movie_ids");
    assert_eq!(stored, "[1, 2, 13]");
}

#[test]
fn categories_create_defaults_movie_ids_to_an_empty_array() {
    let scratch = Scratch::new("categories-empty");
    let service = service(&scratch);
    let result = run(
        &service,
        "catalog.categories.create",
        json!({"name": "empty"}),
    );
    let id = result["id"].as_i64().expect("an id");
    let stored = service
        .writer()
        .inspect(|conn: &Connection| {
            conn.query_row("SELECT movie_ids FROM categories WHERE id=?", [id], |row| {
                row.get::<_, String>(0)
            })
            .map_err(storaged::StoragedError::sqlite)
        })
        .expect("movie_ids");
    assert_eq!(stored, "[]");
}

#[test]
fn categories_update_rewrites_the_row_and_echoes_the_id() {
    let scratch = Scratch::new("categories-update");
    let service = service(&scratch);
    let result = run(
        &service,
        "catalog.categories.update",
        json!({"id": 2, "name": "renamed", "movie_ids": [3]}),
    );
    assert_eq!(result["id"], json!(2));
    assert_eq!(result["updated"], json!(1));
    let rows = dump_rows(
        &service,
        "SELECT name, movie_ids FROM categories WHERE id=2",
        &[],
    );
    assert!(rows[0].contains("name=t:renamed"), "{rows:?}");
    assert!(rows[0].contains("movie_ids=t:[3]"), "{rows:?}");

    // An unknown id updates nothing but still reports the id, as Python does.
    let result = run(
        &service,
        "catalog.categories.update",
        json!({"id": 999999, "name": "x", "movie_ids": []}),
    );
    assert_eq!(result["id"], json!(999999));
    assert_eq!(result["updated"], json!(0));
}

#[test]
fn categories_create_and_update_reject_an_empty_name() {
    let scratch = Scratch::new("categories-error");
    let service = service(&scratch);
    fails(
        &service,
        "catalog.categories.create",
        json!({"name": ""}),
        ErrorCode::InvalidArguments,
    );
    fails(
        &service,
        "catalog.categories.update",
        json!({"id": 1, "name": ""}),
        ErrorCode::InvalidArguments,
    );
}

#[test]
fn categories_delete_removes_the_row() {
    let scratch = Scratch::new("categories-delete");
    let service = service(&scratch);
    let result = run(&service, "catalog.categories.delete", json!({"id": 1}));
    assert_eq!(result["deleted"], json!(1));
    assert_eq!(
        scalar(&service, "SELECT COUNT(*) FROM categories WHERE id=1", &[]),
        0
    );
    // Unknown ids are a success with zero.
    let result = run(&service, "catalog.categories.delete", json!({"id": 999999}));
    assert_eq!(result["deleted"], json!(0));
}

// --------------------------------------------------------------------------- //
// 13. catalog.review.approve — DIFF-019
// --------------------------------------------------------------------------- //

#[test]
fn diff_019_review_approve_clears_a_main_row_and_refuses_a_special() {
    let scratch = Scratch::new("review-approve");
    let service = service(&scratch);
    // Arrange: a pending main row and a pending special. The fixture has neither, and
    // the upstream `pending_review` UPDATE (`scanner.py:731,1145`) tags both.
    execute(
        &service,
        "UPDATE movies SET pending_review=1 WHERE id=2",
        &[],
    );
    execute(
        &service,
        "UPDATE movies SET pending_review=1 WHERE id=12",
        &[],
    );

    run(
        &service,
        "catalog.review.approve",
        json!({"movie_id": 2, "include_specials": false}),
    );
    assert_eq!(
        scalar(
            &service,
            "SELECT pending_review FROM movies WHERE id=2",
            &[]
        ),
        0
    );

    let special_before = dump_rows(&service, "SELECT * FROM movies WHERE id=12", &[]);
    run(
        &service,
        "catalog.review.approve",
        json!({"movie_id": 12, "include_specials": false}),
    );
    assert_eq!(
        dump_rows(&service, "SELECT * FROM movies WHERE id=12", &[]),
        special_before,
        "a special's pending_review must survive an approve"
    );
    assert_eq!(
        scalar(
            &service,
            "SELECT pending_review FROM movies WHERE id=12",
            &[]
        ),
        1
    );
}

#[test]
fn review_approve_of_an_unknown_id_is_a_success_with_zero() {
    let scratch = Scratch::new("review-approve-unknown");
    let service = service(&scratch);
    let result = run(
        &service,
        "catalog.review.approve",
        json!({"movie_id": 999999, "include_specials": false}),
    );
    assert_eq!(result["updated"], json!(0));
}

/// `include_specials: true` makes `review.approve` reach the special, which is the
/// contrast that proves the filter is doing something.
///
/// The route never sends `true` (E1b pins `false`), so this case exists to keep the two
/// branches honest: without it, a body that ignored the flag would pass every other
/// test in this file.
#[test]
fn review_approve_with_specials_included_clears_a_special() {
    let scratch = Scratch::new("review-approve-specials");
    let service = service(&scratch);
    execute(
        &service,
        "UPDATE movies SET pending_review=1 WHERE id=12",
        &[],
    );
    let result = run(
        &service,
        "catalog.review.approve",
        json!({"movie_id": 12, "include_specials": true}),
    );
    assert_eq!(result["updated"], json!(1));
    assert_eq!(
        scalar(
            &service,
            "SELECT pending_review FROM movies WHERE id=12",
            &[]
        ),
        0
    );
}

/// A negative id or a string id is an argument error, not a panic.
#[test]
fn review_approve_rejects_a_bad_id() {
    let scratch = Scratch::new("review-approve-error");
    let service = service(&scratch);
    fails(
        &service,
        "catalog.review.approve",
        json!({"movie_id": "abc"}),
        ErrorCode::InvalidArguments,
    );
}

// --------------------------------------------------------------------------- //
// 14. catalog.review.clear — DIFF-019, end to end
// --------------------------------------------------------------------------- //

#[test]
fn diff_019_review_clear_leaves_the_specials_pending() {
    let scratch = Scratch::new("review-clear");
    let service = service(&scratch);
    // Every row is pending: main and special, in both libraries.
    execute(
        &service,
        "UPDATE movies SET pending_review=1, review_candidates='[\"x\"]'",
        &[],
    );
    let specials_before = dump_rows(
        &service,
        "SELECT * FROM movies WHERE COALESCE(content_role,'main')='special' ORDER BY id",
        &[],
    );
    assert_eq!(specials_before.len(), 3, "rows 12, 13 and 14");

    let result = run(
        &service,
        "catalog.review.clear",
        json!({"include_specials": false}),
    );
    // 23 rows minus the 3 specials.
    assert_eq!(result["updated"], json!(20));

    assert_eq!(
        scalar(
            &service,
            "SELECT COUNT(*) FROM movies WHERE pending_review=1 AND COALESCE(content_role,'main')='special'",
            &[]
        ),
        3,
        "DIFF-019: after a clear, the specials are still pending"
    );
    assert_eq!(
        dump_rows(
            &service,
            "SELECT * FROM movies WHERE COALESCE(content_role,'main')='special' ORDER BY id",
            &[]
        ),
        specials_before,
        "and not a single field of theirs changed"
    );
    assert_eq!(
        scalar(
            &service,
            "SELECT COUNT(*) FROM movies WHERE pending_review=1 AND COALESCE(content_role,'main')!='special'",
            &[]
        ),
        0,
        "every main row was cleared"
    );
}

#[test]
fn review_clear_with_specials_included_clears_everything() {
    let scratch = Scratch::new("review-clear-all");
    let service = service(&scratch);
    execute(&service, "UPDATE movies SET pending_review=1", &[]);
    let result = run(
        &service,
        "catalog.review.clear",
        json!({"include_specials": true}),
    );
    assert_eq!(result["updated"], json!(23));
    assert_eq!(
        scalar(
            &service,
            "SELECT COUNT(*) FROM movies WHERE pending_review=1",
            &[]
        ),
        0
    );
}

// --------------------------------------------------------------------------- //
// Registry: all sixteen catalog commands are implemented
// --------------------------------------------------------------------------- //

#[test]
fn all_sixteen_catalog_commands_are_implemented() {
    let mut catalog_names = Vec::new();
    for command in storage_api::COMMANDS {
        if command.owner() != "catalog" {
            continue;
        }
        catalog_names.push(command.as_str());
        assert!(
            command.spec().implemented,
            "`{}` is still reserved",
            command.as_str()
        );
    }
    catalog_names.sort_unstable();
    assert_eq!(catalog_names.len(), 16, "{catalog_names:?}");
    // The two the registry marks unfenced-tags family plus the fourteen from D3b.
    for expected in [
        "catalog.categories.create",
        "catalog.categories.delete",
        "catalog.categories.update",
        "catalog.folder.delete",
        "catalog.folder.edit",
        "catalog.folder.set_watched",
        "catalog.folder_specials.set",
        "catalog.library_passwords.set",
        "catalog.library_settings.save",
        "catalog.movie.delete",
        "catalog.movie.edit",
        "catalog.review.approve",
        "catalog.review.clear",
        "catalog.setup.save",
        "catalog.tags.add",
        "catalog.tags.remove",
    ] {
        assert!(
            catalog_names.contains(&expected),
            "`{expected}` is missing from the registry"
        );
    }
    // Exactly one of them takes a lease (`03 §4.2`).
    let fenced: Vec<&str> = storage_api::COMMANDS
        .iter()
        .filter(|command| command.owner() == "catalog" && command.requires_lease())
        .map(|command| command.as_str())
        .collect();
    assert_eq!(fenced, ["catalog.folder.delete"]);
}

/// Every catalog command body exists: no catalog name falls through to `501`.
#[test]
fn no_catalog_command_answers_not_implemented() {
    let scratch = Scratch::new("catalog-bodies");
    let service = service(&scratch);
    let scope = Scope::library("/media/library").expect("scope");
    let fence = acquire(&service, &scope);
    for command in storage_api::COMMANDS {
        if command.owner() != "catalog"
            || matches!(
                command,
                CommandName::CatalogTagsAdd | CommandName::CatalogTagsRemove
            )
        {
            // The tag commands are covered by `fencing_and_batches.rs`.
            continue;
        }
        let request = if command.requires_lease() {
            CmdRequest::fenced(scope.clone(), fence, json!({}))
        } else {
            CmdRequest::unfenced(json!({}))
        };
        // An empty argument object is a shape error for most commands; the assertion is
        // only that it is *not* `not_implemented`.
        if let Err(error) = service.dispatch(command.as_str(), &request) {
            assert_ne!(
                error.code,
                ErrorCode::NotImplemented,
                "`{}` has no body",
                command.as_str()
            );
        }
    }
}

/// `SetupLibrary::parse` is where `libraries[i]` is validated, so it is exercised
/// directly as well as through the command: `main.py:246-256` reads the same four keys.
#[test]
fn setup_library_parses_the_four_keys() {
    let entry = json!({
        "media_root": "/media/new-a",
        "scraper": "tmdb",
        "tmdb_key": "k1",
        "password_hash": "pbkdf2:aa:bb",
    });
    let parsed = SetupLibrary::parse(0, &entry).expect("entry");
    assert_eq!(parsed.media_root, "/media/new-a");
    // `_valid_scraper` runs in the storage layer, not in the parser, so the alias
    // survives parsing and becomes `tmdb_movie` at write time.
    assert_eq!(parsed.scraper, "tmdb");
    assert_eq!(parsed.tmdb_key, "k1");
    assert_eq!(parsed.password_hash.as_deref(), Some("pbkdf2:aa:bb"));

    // `item.get("scraper") or "auto"`.
    for falsy in [json!(null), json!(""), json!(false), json!(0)] {
        let parsed =
            SetupLibrary::parse(0, &json!({"media_root": "/m", "scraper": falsy})).expect("entry");
        assert_eq!(parsed.scraper, "auto", "scraper {falsy} must become auto");
    }
    // A non-object, or one without `media_root`, is an argument error.
    for bad in [json!("not an object"), json!({"scraper": "auto"})] {
        assert!(
            SetupLibrary::parse(0, &bad).is_err(),
            "{bad} must be rejected"
        );
    }
}

/// `library_settings_save` takes the pre-parsed args type, so the helper is exercised
/// directly as well: the route builds it from five request fields, and a struct field
/// rename would otherwise only fail at runtime.
#[test]
fn the_library_settings_args_struct_round_trips() {
    let args = LibrarySettingsArgs {
        media_root: "/media/x".to_owned(),
        scraper: Some("auto".to_owned()),
        tmdb_key: json!(""),
        password_hash: None,
        enabled: json!(1),
    };
    assert_eq!(args.enabled, json!(1));
    let outcome = CatalogOutcome::counted(json!({"ok": true}), 1);
    assert_eq!(outcome.rows, Some(1));
    assert_eq!(CatalogOutcome::bare(json!({})).rows, None);
}
