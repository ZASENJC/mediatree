//! `scan.*`: what a scan may write and what it may never touch.

mod support;

use serde_json::{json, Value as Json};
use storage_api::MAX_UPSERT_ITEMS;
use storaged::{ErrorCode, Service};
use support::{acquire, rows, run, seed, service, Lease, Scratch};

const TWO_LIBRARIES: &str = "
INSERT INTO movies (id, path, code, media_root, folder_levels) VALUES
  (1, '/a/1.mkv', '1', '/a', 'x'), (2, '/a/2.mkv', '2', '/a', 'x'), (3, '/b/1.mkv', '1', '/b', 'x');
INSERT INTO user_data (user_id, item_id, played) VALUES ('web', '1', 1), ('web', '3', 1);
INSERT INTO tags (movie_id, tag) VALUES (1, 'favorite'), (3, 'favorite');";

fn rejected(service: &Service, lease: &Lease, name: &str, args: Json) -> ErrorCode {
    let error = service.dispatch(name, &lease.request(args)).unwrap_err();
    error.code
}

fn ids(service: &Service) -> Vec<Json> {
    rows(service, "SELECT id FROM movies ORDER BY id")
}

/// D04: the lease named one library and the ids another, so a cleanup of `/a` could remove
/// the films of `/b`.
#[test]
fn a_cleanup_cannot_remove_another_librarys_movies() {
    let scratch = Scratch::new("cleanup");
    let service = service(&scratch);
    seed(&service, TWO_LIBRARIES);
    let lease = acquire(&service, "/a", "scan@1");
    let args = |root: &str, movies: Json| json!({ "media_root": root, "movies": movies, "guard_report": {} });
    let name = "scan.remove_movies";
    let first = json!({ "id": 1, "path": "/a/1.mkv" });
    let other = json!({ "id": 3, "path": "/b/1.mkv" });
    assert_eq!(
        rejected(&service, &lease, name, args("/a", json!([first, other]))),
        ErrorCode::ScopeMismatch
    );
    assert_eq!(
        rejected(&service, &lease, name, args("/b", json!([other]))),
        ErrorCode::ScopeMismatch
    );
    assert_eq!(
        ids(&service).len(),
        3,
        "nothing is removed by a rejected request"
    );

    let done = lease.run(
        &service,
        name,
        args(
            "/a",
            json!([
                first,
                first,
                { "id": 2, "path": "/a/another.mkv" },
                { "id": 99, "path": "/a/99.mkv" },
            ]),
        ),
    );
    assert_eq!(done, json!({ "removed": 1 }));
    assert_eq!(ids(&service), [json!([2]), json!([3])]);
    assert_eq!(
        rows(&service, "SELECT item_id FROM user_data").len(),
        2,
        "history is kept"
    );
}

/// D19: a cleanup without its safety report was accepted.
#[test]
fn a_cleanup_has_to_say_which_guards_passed() {
    let scratch = Scratch::new("guard");
    let service = service(&scratch);
    seed(&service, TWO_LIBRARIES);
    let lease = acquire(&service, "/a", "scan@1");
    let args = json!({ "media_root": "/a", "movies": [{ "id": 1, "path": "/a/1.mkv" }] });
    assert_eq!(
        rejected(&service, &lease, "scan.remove_movies", args),
        ErrorCode::InvalidArguments
    );
    assert_eq!(ids(&service).len(), 3);
}

/// D04: an upsert is found by path, so it could rewrite and move another library's row.
#[test]
fn a_scan_cannot_write_outside_its_library() {
    let scratch = Scratch::new("upsert-scope");
    let service = service(&scratch);
    seed(&service, TWO_LIBRARIES);
    let lease = acquire(&service, "/a", "scan@1");
    let item = |path: &str, root: &str| json!({ "items": [{ "path": path, "code": "z", "media_root": root }] });
    for (path, root) in [
        ("/b/1.mkv", "/a"),
        ("/b/1.mkv", "/b"),
        ("/ab/1.mkv", "/a"),
        ("/a", "/a"),
        ("/a/../b/1.mkv", "/a"),
        ("/a/x/../../b/1.mkv", "/a"),
        ("/a/./1.mkv", "/a"),
        ("/a//1.mkv", "/a"),
        ("/a/x/", "/a"),
    ] {
        let code = rejected(&service, &lease, "scan.upsert_movies", item(path, root));
        assert_eq!(code, ErrorCode::ScopeMismatch, "{path} in {root}");
    }
    assert_eq!(
        rows(&service, "SELECT code, media_root FROM movies WHERE id=3"),
        [json!(["1", "/b"])]
    );
    // On Linux a backslash is part of the name.
    for path in ["/a/sub/3.mkv", "/a/..x/.y/4...mkv", "/a/x\\..\\5.mkv"] {
        lease.run(&service, "scan.upsert_movies", item(path, "/a"));
    }
    assert_eq!(ids(&service).len(), 6);
}

#[test]
fn one_upsert_is_bounded() {
    let scratch = Scratch::new("bounded");
    let service = service(&scratch);
    let lease = acquire(&service, "/a", "scan@1");
    let item =
        |index| json!({ "path": format!("/a/{index}.mkv"), "code": "c", "media_root": "/a" });
    let items: Vec<Json> = (0..=MAX_UPSERT_ITEMS).map(item).collect();
    let args = json!({ "items": items });
    assert_eq!(
        rejected(&service, &lease, "scan.upsert_movies", args),
        ErrorCode::InvalidArguments
    );
}

/// D18: for the two columns Python treats that way, a missing key and `null` differ.
#[test]
fn a_missing_key_keeps_the_default_and_null_does_not() {
    let scratch = Scratch::new("absent");
    let service = service(&scratch);
    let lease = acquire(&service, "/a", "scan@1");
    let args = json!({ "items": [
        { "path": "/a/1.mkv", "code": "c", "media_root": "/a" },
        { "path": "/a/2.mkv", "code": "c", "media_root": "/a",
          "external_audio_tracks": null, "local_metadata": null },
    ]});
    lease.run(&service, "scan.upsert_movies", args);
    let stored = rows(
        &service,
        "SELECT external_audio_tracks, local_metadata FROM movies ORDER BY id",
    );
    assert_eq!(stored, [json!(["[]", "{}"]), json!([null, null])]);
}

#[test]
fn new_media_roots_are_registered_once_and_only_after_setup() {
    let scratch = Scratch::new("register");
    let service = service(&scratch);
    let register = || {
        let args = json!({ "media_roots": ["/a", "/b", "/b/"] });
        run(&service, "scan.register_libraries", args)["registered"].clone()
    };
    assert_eq!(register(), json!([]), "the wizard has not run");
    let known = json!({ "media_root": "/a/", "scraper": "none", "enabled": 0 });
    run(&service, "catalog.library_settings.save", known);
    assert_eq!(register(), json!(["/b"]));
    assert_eq!(register(), json!([]));
    let sql = "SELECT media_root, scraper, enabled FROM library_settings ORDER BY media_root";
    assert_eq!(
        rows(&service, sql),
        [json!(["/a/", "none", 0]), json!(["/b", "auto", 1])]
    );
}

/// DIFF-009: rows without a library are removed once, and only when a library exists.
#[test]
fn migration_reports_whether_the_old_rows_were_cleaned() {
    let scratch = Scratch::new("rootless");
    let service = service(&scratch);
    seed(&service, "INSERT INTO movies (id, path, code, media_root) VALUES (1,'/x','x',''), (2,'/a/y','y','/a')");
    let cleanup = || run(&service, "admin.migrate", json!({}))["media_root_cleanup"].clone();
    assert_eq!(cleanup(), json!({ "ran": false, "removed": 0 }));
    assert_eq!(ids(&service).len(), 2);
    run(
        &service,
        "catalog.library_settings.save",
        json!({ "media_root": "/a" }),
    );
    assert_eq!(cleanup(), json!({ "ran": true, "removed": 1 }));
    assert_eq!(ids(&service), [json!([2])]);
}
