//! `catalog.*` writes on movies, tags, categories and the review queue, on a copy of the
//! golden catalog database.

mod support;

use serde_json::{json, Value as Json};
use storage_api::args::PluginManifest;
use storage_api::COMMANDS;
use storaged::{ErrorCode, Service};
use support::{acquire, fails, rows, run, seed, Scratch};

const ROOT: &str = "/media/library";
const SPECIALS: &str = "SELECT * FROM movies WHERE content_role='special' ORDER BY id";
const OTHER_LIBRARY: &str = "SELECT * FROM movies WHERE media_root='/media/library2' ORDER BY id";
/// Folders that `LIKE '100%/%'` and `LIKE '%'` treat alike unless the name is escaped.
const WILDCARDS: &str = "INSERT INTO movies (id, path, code, folder_levels, media_root) VALUES
  (9001, '/e/1', '1', '100%', '/e'), (9002, '/e/2', '2', '100%/sub', '/e'),
  (9003, '/e/3', '3', '100X/abc', '/e'), (9004, '/e/4', '4', '100%X/abc', '/e');";

fn service(scratch: &Scratch) -> Service {
    support::service_on(scratch, "golden/catalog_queries/catalog_queries.db")
}

fn count(service: &Service, sql: &str) -> usize {
    rows(service, sql).len()
}

fn folder(name: &str, more: Json) -> Json {
    let mut args = json!({ "folder_levels": name, "media_root": ROOT });
    for (key, value) in more.as_object().unwrap() {
        args[key] = value.clone();
    }
    args
}

/// DIFF-030 and B05: extras are skipped, whatever the caller asks for.
#[test]
fn a_folder_edit_leaves_extras_and_other_libraries_alone() {
    let scratch = Scratch::new("folder-edit");
    let service = service(&scratch);
    let before = (rows(&service, SPECIALS), rows(&service, OTHER_LIBRARY));
    let fields = json!({ "title": "Renamed", "release_date": "", "duration": 95 });
    let args = folder(
        "Show",
        json!({ "fields": fields, "include_specials": true }),
    );
    assert_eq!(
        run(&service, "catalog.folder.edit", args),
        json!({ "updated": 4 })
    );
    let edited = "SELECT id FROM movies WHERE title='Renamed' AND duration=95";
    assert_eq!(count(&service, edited), 4);
    assert_eq!(
        (rows(&service, SPECIALS), rows(&service, OTHER_LIBRARY)),
        before
    );

    for bad in [
        json!({}),
        json!({ "title": "" }),
        json!({ "title": ["x"] }),
        json!({ "code": "x" }),
    ] {
        let args = folder("Show", json!({ "fields": bad }));
        fails(
            &service,
            "catalog.folder.edit",
            args,
            ErrorCode::InvalidArguments,
        );
    }
    let args = folder("", json!({ "fields": { "title": "x" } }));
    fails(
        &service,
        "catalog.folder.edit",
        args,
        ErrorCode::InvalidArguments,
    );
}

#[test]
fn a_folder_delete_takes_extras_and_tags_but_keeps_history() {
    let scratch = Scratch::new("folder-delete");
    let service = service(&scratch);
    let before = rows(&service, OTHER_LIBRARY);
    let history = count(&service, "SELECT * FROM user_data");
    let lease = acquire(&service, ROOT, "catalog@1");
    let gone = lease.run(&service, "catalog.folder.delete", folder("Show", json!({})));
    assert_eq!(gone, json!({ "deleted": 6 }));
    let left = "SELECT id FROM movies WHERE id IN (4,5,6,7,12,13) \
                UNION SELECT movie_id FROM tags WHERE movie_id IN (4,5,6,7,12,13)";
    assert_eq!(count(&service, left), 0);
    assert_eq!(count(&service, "SELECT * FROM user_data"), history);
    assert_eq!(rows(&service, OTHER_LIBRARY), before);

    let nameless = lease.request(folder("", json!({})));
    let refused = service.dispatch("catalog.folder.delete", &nameless);
    assert_eq!(refused.unwrap_err().code, ErrorCode::InvalidArguments);
    let mut other = folder("Show", json!({}));
    other["media_root"] = json!("/media/library2");
    let refused = service.dispatch("catalog.folder.delete", &lease.request(other));
    assert_eq!(refused.unwrap_err().code, ErrorCode::ScopeMismatch);
    fails(
        &service,
        "catalog.folder.delete",
        folder("Alpha", json!({})),
        ErrorCode::ScopeRequired,
    );
    assert_eq!(rows(&service, OTHER_LIBRARY), before);
}

/// Python's edit and delete let `%` and `_` in a folder name match other folders.
#[test]
fn a_wildcard_in_a_folder_name_is_literal() {
    let scratch = Scratch::new("wildcard");
    let service = service(&scratch);
    seed(&service, WILDCARDS);
    let args = |more: Json| {
        let mut args = folder("100%", more);
        args["media_root"] = json!("/e");
        args
    };
    let ids = |sql: &str| rows(&service, sql);
    let expected = [json!([9001]), json!([9002])];
    run(
        &service,
        "catalog.folder.edit",
        args(json!({ "fields": { "title": "esc" } })),
    );
    assert_eq!(
        ids("SELECT id FROM movies WHERE title='esc' ORDER BY id"),
        expected
    );
    run(&service, "catalog.folder.set_watched", args(json!({})));
    assert_eq!(
        ids("SELECT movie_id FROM tags WHERE movie_id>9000 ORDER BY movie_id"),
        expected
    );
    let lease = acquire(&service, "/e", "catalog@1");
    lease.run(&service, "catalog.folder.delete", args(json!({})));
    let left = ids("SELECT id FROM movies WHERE id>9000 ORDER BY id");
    assert_eq!(left, [json!([9003]), json!([9004])]);
}

// DIFF-101
/// `LIKE` ignores the case of ASCII letters, so deleting `Anime` took `anime/S1` with it.
#[test]
fn a_folder_that_differs_only_in_case_is_another_folder() {
    let scratch = Scratch::new("case");
    let service = support::service(&scratch);
    seed(
        &service,
        "INSERT INTO movies (id, path, code, media_root, folder_levels) VALUES
           (1, '/m/Anime/S1/1.mkv', '1', '/m', 'Anime/S1'),
           (2, '/m/anime/S1/1.mkv', '1', '/m', 'anime/S1'), (3, '/m/anime/2.mkv', '2', '/m', 'anime');
         INSERT INTO tags (movie_id, tag) VALUES (2, 'watched');",
    );
    let other = "SELECT m.*, t.tag FROM movies m LEFT JOIN tags t ON t.movie_id=m.id
                 WHERE m.id > 1 ORDER BY m.id";
    let before = rows(&service, other);
    let lease = acquire(&service, "/m", "scan@1");
    let fields = json!({ "title": "new" });
    let episode = |id: i64| {
        let core = json!({ "tmdb_id": 7, "tmdb_season": 1, "tmdb_episode": id });
        json!({ "movie_id": id, "core": core })
    };
    for (name, leased, more, changed) in [
        (
            "catalog.folder.edit",
            false,
            json!({ "fields": fields }),
            "updated",
        ),
        ("catalog.folder.set_watched", false, json!({}), "updated"),
        (
            "catalog.folder.set_watched",
            false,
            json!({ "add": false }),
            "updated",
        ),
        (
            "artwork.set_folder_cover",
            false,
            json!({ "cover_remote": "u", "cover_local": "k" }),
            "updated",
        ),
        (
            "artwork.set_folder_backdrop",
            false,
            json!({ "fanart_local": "f" }),
            "updated",
        ),
        (
            "metadata.apply_scraped",
            true,
            json!({ "fields": fields, "replace": true }),
            "updated",
        ),
        (
            "metadata.match_episodes",
            true,
            json!({ "episodes": [episode(1), episode(2)] }),
            "updated",
        ),
        ("catalog.folder.delete", true, json!({}), "deleted"),
    ] {
        let mut args = folder("Anime", more);
        args["media_root"] = json!("/m");
        let done = match leased {
            true => lease.run(&service, name, args),
            false => run(&service, name, args),
        };
        assert_eq!(done[changed], 1, "{name}: {done}");
        assert_eq!(rows(&service, other), before, "{name}");
    }
    assert_eq!(count(&service, "SELECT id FROM movies"), 2);
}

#[test]
fn a_folder_is_marked_watched_without_its_extras() {
    let scratch = Scratch::new("folder-watched");
    let service = service(&scratch);
    let tagged = |ids: &str| {
        count(
            &service,
            &format!("SELECT * FROM tags WHERE tag='watched' AND movie_id IN ({ids})"),
        )
    };
    let extras = tagged("12,13");
    run(
        &service,
        "catalog.folder.set_watched",
        folder("Show", json!({ "include_specials": true })),
    );
    assert_eq!((tagged("4,5,6,7"), tagged("12,13")), (4, extras));
    let everywhere =
        |add: bool| json!({ "folder_levels": "Show/S01", "tag": "watched", "add": add });
    run(&service, "catalog.folder.set_watched", everywhere(true));
    assert_eq!(tagged("4,5,15"), 3, "no media root means every library");
    run(&service, "catalog.folder.set_watched", everywhere(false));
    assert_eq!(tagged("4,5,15"), 0);
    fails(
        &service,
        "catalog.folder.set_watched",
        folder("", json!({})),
        ErrorCode::InvalidArguments,
    );
}

#[test]
fn folder_extras_visibility_is_stored_once() {
    let scratch = Scratch::new("folder-specials");
    let service = service(&scratch);
    for (name, show) in [("Show", false), ("Show", true), ("Alpha", false)] {
        let args = folder(name, json!({ "show_specials": show }));
        assert_eq!(
            run(&service, "catalog.folder_specials.set", args),
            json!({ "show_specials": show })
        );
    }
    let sql = "SELECT folder_levels, show_specials FROM folder_special_settings \
               WHERE media_root='/media/library' AND folder_levels IN ('Show','Alpha') ORDER BY 1";
    assert_eq!(
        rows(&service, sql),
        [json!(["Alpha", 0]), json!(["Show", 1])]
    );
    fails(
        &service,
        "catalog.folder_specials.set",
        folder("", json!({})),
        ErrorCode::InvalidArguments,
    );
}

#[test]
fn a_movie_edit_writes_the_given_columns_and_null_clears() {
    let scratch = Scratch::new("movie-edit");
    let service = service(&scratch);
    let edit = |id: i64, fields: Json| {
        run(
            &service,
            "catalog.movie.edit",
            json!({ "movie_id": id, "fields": fields }),
        )
    };
    let fields = json!({ "title": "New", "code": "N-1", "actress": "A", "release_date": "2020-01-01", "duration": 120, "cover_remote": "x" });
    assert_eq!(edit(1, fields), json!({ "updated": 1 }));
    let sql = "SELECT title, code, actress, release_date, duration, cover_remote='x' FROM movies WHERE id=1";
    let stored = rows(&service, sql).pop().unwrap();
    assert_eq!(
        stored.as_array().unwrap()[..5],
        json!(["New", "N-1", "A", "2020-01-01", 120])
            .as_array()
            .unwrap()[..]
    );
    assert_ne!(stored[5], json!(1), "other columns are not editable");
    edit(1, json!({ "title": null }));
    assert_eq!(
        rows(&service, "SELECT title FROM movies WHERE id=1"),
        [json!([null])]
    );
    assert_eq!(
        edit(999_999, json!({ "title": "x" })),
        json!({ "updated": 0 })
    );
    let bad = json!({ "movie_id": 1, "fields": { "cover_remote": "x" } });
    fails(
        &service,
        "catalog.movie.edit",
        bad,
        ErrorCode::InvalidArguments,
    );
}

#[test]
fn a_movie_delete_takes_its_tags_and_keeps_its_history() {
    let scratch = Scratch::new("movie-delete");
    let service = service(&scratch);
    assert_eq!(count(&service, "SELECT * FROM tags WHERE movie_id=1"), 2);
    let delete = |id: i64| run(&service, "catalog.movie.delete", json!({ "movie_id": id }));
    assert_eq!(
        (delete(1), delete(999_999)),
        (json!({ "deleted": 1 }), json!({ "deleted": 0 }))
    );
    assert_eq!(count(&service, "SELECT * FROM tags WHERE movie_id=1"), 0);
    assert_eq!(
        count(&service, "SELECT * FROM user_data WHERE item_id='1'"),
        1
    );
    fails(
        &service,
        "catalog.movie.delete",
        json!({ "movie_id": "1" }),
        ErrorCode::InvalidArguments,
    );
}

/// B02 and B07: the id alone decides between update and create, and the list is stored as
/// `json.dumps` writes it.
#[test]
fn categories_follow_save_category() {
    let scratch = Scratch::new("categories");
    let service = service(&scratch);
    let save = |name: &str, args: Json| run(&service, name, args);
    let stored = |id: &Json| {
        rows(
            &service,
            &format!("SELECT name, movie_ids FROM categories WHERE id={id}"),
        )
    };
    let created = save(
        "catalog.categories.create",
        json!({ "name": "语料", "movie_ids": [1, "二", 1.0] }),
    )["id"]
        .clone();
    assert_eq!(stored(&created), [json!(["语料", "[1, \"\\u4e8c\", 1.0]"])]);
    let empty = save(
        "catalog.categories.update",
        json!({ "id": 0, "name": "empty" }),
    )["id"]
        .clone();
    assert_eq!(stored(&empty), [json!(["empty", "[]"])]);
    let updated = save(
        "catalog.categories.create",
        json!({ "id": created, "name": "renamed", "movie_ids": null }),
    );
    assert_eq!(updated, json!({ "id": created, "updated": 1 }));
    assert_eq!(stored(&created), [json!(["renamed", "null"])]);
    let missing = save(
        "catalog.categories.update",
        json!({ "id": 999_999, "name": "x" }),
    );
    assert_eq!(missing, json!({ "id": 999_999, "updated": 0 }));
    fails(
        &service,
        "catalog.categories.create",
        json!({ "name": "" }),
        ErrorCode::InvalidArguments,
    );
    assert_eq!(
        save("catalog.categories.delete", json!({ "id": created })),
        json!({ "deleted": 1 })
    );
    assert_eq!(stored(&created), Vec::<Json>::new());
}

/// DIFF-019 and B05: extras never leave or enter the review queue here.
#[test]
fn reviewing_skips_extras() {
    let scratch = Scratch::new("review");
    let service = service(&scratch);
    seed(
        &service,
        "UPDATE movies SET pending_review=1, review_candidates='[1]'",
    );
    let extras = rows(&service, SPECIALS);
    let approve = |id: i64| {
        run(
            &service,
            "catalog.review.approve",
            json!({ "movie_id": id, "include_specials": true }),
        )
    };
    assert_eq!(
        (approve(2), approve(12)),
        (json!({ "updated": 1 }), json!({ "updated": 0 }))
    );
    run(
        &service,
        "catalog.review.clear",
        json!({ "include_specials": true }),
    );
    let waiting = "SELECT id FROM movies WHERE pending_review=1 OR review_candidates IS NOT NULL";
    assert_eq!(count(&service, waiting), extras.len());
    assert_eq!(rows(&service, SPECIALS), extras);
}

fn manifest(name: &str, version: &str) -> PluginManifest {
    serde_json::from_value(json!({
        "name": name, "version": version, "label": "L", "description": "说明",
        "supported_media_types": ["movie", "剧"], "entrypoint": "plugin.wasm", "class_name": "P",
    }))
    .unwrap()
}

const PLUGINS: &str =
    "SELECT name, version, enabled, builtin, deleted, error FROM scraper_plugins ORDER BY name";

#[test]
fn an_uploaded_plugin_is_installed_switched_and_removed() {
    let scratch = Scratch::new("plugin");
    let service = support::service(&scratch);
    let install = |version: &str, enabled: bool| {
        let args = json!({ "manifest": manifest("mine", version), "installed_path": "/p", "enabled": enabled, "error": "" });
        run(&service, "metadata.plugins.upsert", args)
    };
    assert_eq!(install("1", false), json!({ "name": "mine" }));
    let types = rows(
        &service,
        "SELECT supported_media_types, description FROM scraper_plugins",
    );
    assert_eq!(types, [json!(["[\"movie\", \"\\u5267\"]", "说明"])]);
    let error = json!({ "name": "mine", "error": "boom" });
    run(&service, "metadata.plugins.record_error", error);
    let set = |enabled: bool| {
        run(
            &service,
            "metadata.plugins.set_enabled",
            json!({ "name": "mine", "enabled": enabled }),
        )
    };
    set(false);
    assert_eq!(
        rows(&service, PLUGINS),
        [json!(["mine", "1", 0, 0, 0, "boom"])]
    );
    set(true);
    assert_eq!(rows(&service, PLUGINS), [json!(["mine", "1", 1, 0, 0, ""])]);
    install("2", true);
    assert_eq!(rows(&service, PLUGINS), [json!(["mine", "2", 1, 0, 0, ""])]);

    let library = json!({ "media_root": "/a", "scraper": "mine" });
    run(&service, "catalog.library_settings.save", library);
    let mine = json!({ "name": "mine" });
    fails(
        &service,
        "metadata.plugins.delete",
        mine.clone(),
        ErrorCode::Conflict,
    );
    run(
        &service,
        "catalog.library_settings.save",
        json!({ "media_root": "/a" }),
    );
    let removed = run(&service, "metadata.plugins.delete", mine.clone());
    assert_eq!(removed, json!({ "builtin": false, "installed_path": "/p" }));
    fails(
        &service,
        "metadata.plugins.delete",
        mine,
        ErrorCode::NotFound,
    );
}

#[test]
fn a_builtin_is_hidden_and_its_libraries_move_to_the_default() {
    let scratch = Scratch::new("builtin");
    let service = support::service(&scratch);
    let sync = |version: &str| {
        let args =
            json!({ "manifests": [manifest("auto", version), manifest("bangumi", version)] });
        run(&service, "metadata.plugins.sync_builtin", args)
    };
    assert_eq!(
        (sync("1"), sync("1")),
        (json!({ "changed": 2 }), json!({ "changed": 0 }))
    );
    seed(
        &service,
        "INSERT INTO library_settings (media_root, scraper) VALUES ('/a','auto'), ('/b','bangumi')",
    );
    let hidden = run(
        &service,
        "metadata.plugins.delete",
        json!({ "name": "auto" }),
    );
    assert_eq!(
        hidden,
        json!({ "builtin": true, "fallback": "tmdb_movie", "libraries": 1 })
    );
    assert_eq!(sync("2"), json!({ "changed": 2 }));
    let expected = [
        json!(["auto", "2", 0, 1, 1, ""]),
        json!(["bangumi", "2", 1, 1, 0, ""]),
    ];
    assert_eq!(
        rows(&service, PLUGINS),
        expected,
        "an update does not bring it back"
    );
    let scrapers = rows(
        &service,
        "SELECT scraper FROM library_settings ORDER BY media_root",
    );
    assert_eq!(scrapers, [json!(["tmdb_movie"]), json!(["bangumi"])]);
}

#[test]
fn every_registered_command_has_a_body() {
    let scratch = Scratch::new("bodies");
    let service = support::service(&scratch);
    let lease = acquire(&service, "/a", "scan@1");
    for command in COMMANDS {
        assert!(command.spec().implemented);
        let request = if command.requires_lease() {
            lease.request(json!({}))
        } else {
            storage_api::CmdRequest::unfenced(json!({}))
        };
        if let Err(error) = service.dispatch(command.as_str(), &request) {
            assert_eq!(
                error.code,
                ErrorCode::InvalidArguments,
                "{}: {error}",
                command.as_str()
            );
        }
    }
}

/// B06: Python's `sqlite3` refuses these values, so they must not be stored as JSON text.
#[test]
fn a_value_no_column_can_hold_is_refused() {
    let scratch = Scratch::new("values");
    let service = service(&scratch);
    support::seed(
        &service,
        "INSERT INTO movies (id, path, code, media_root, folder_levels, title)
         VALUES (9999, '/a/x/1.mkv', '1', '/a', 'x', 'kept')",
    );
    for bad in [json!(["a"]), json!({ "a": 1 }), json!(u64::MAX)] {
        let fields = json!({ "title": bad });
        let movie = json!({ "movie_id": 9999, "fields": fields });
        fails(
            &service,
            "catalog.movie.edit",
            movie,
            ErrorCode::InvalidArguments,
        );
        let folder = json!({ "media_root": "/a", "folder_levels": "x", "fields": fields });
        fails(
            &service,
            "catalog.folder.edit",
            folder,
            ErrorCode::InvalidArguments,
        );
        let scraped = json!({ "movie_id": 9999, "media_root": "/a", "fields": fields });
        fails(
            &service,
            "metadata.apply_movie",
            scraped,
            ErrorCode::InvalidArguments,
        );
    }
    assert_eq!(
        rows(&service, "SELECT title FROM movies WHERE id=9999"),
        [json!(["kept"])]
    );
}
