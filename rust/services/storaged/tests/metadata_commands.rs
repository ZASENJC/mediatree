//! Metadata and artwork rules the golden recordings do not cover.

mod support;

use serde_json::{json, Value as Json};
use storaged::{ErrorCode, Service};
use support::{acquire, fails, rows, run, seed, service, Scratch};

const SEED: &str = "
INSERT INTO movies (id, path, code, media_root, folder_levels, content_role, title, scraper_source,
                    tmdb_id, bangumi_id, javdb_id, javdb_url, cover_remote, cover_local,
                    pending_review, review_candidates) VALUES
  (1, '/a/x/1.mkv', '1', '/a', 'x', 'main', 'old', 'tmdb', 603, NULL, 'j', 'http://j', 'u0', 'k0', 1, '[1]'),
  (2, '/a/x/2.mkv', '2', '/a', 'x', 'main', 'old', 'javdatabase', 603, NULL, 'j', 'http://j', 'u0', 'k0', 1, '[1]'),
  (3, '/a/x/sp/3.mkv', '3', '/a', 'x/sp', 'special', 'old', NULL, NULL, NULL, NULL, NULL, 'u0', 'k0', 1, '[1]'),
  (4, '/a/x/y/4.mkv', '4', '/a', 'x/y', 'main', 'old', 'bangumi', 5, '7', NULL, NULL, 'u0', 'k0', 0, NULL),
  (5, '/b/x/1.mkv', '5', '/b', 'x', 'main', 'old', 'tmdb', 603, NULL, NULL, NULL, 'u0', 'k0', 0, NULL);";

fn seeded(label: &str) -> (Scratch, Service) {
    let scratch = Scratch::new(label);
    let service = service(&scratch);
    seed(&service, SEED);
    (scratch, service)
}

fn column(service: &Service, name: &str) -> Vec<Json> {
    let found = rows(service, &format!("SELECT {name} FROM movies ORDER BY id"));
    found.into_iter().map(|row| row[0].clone()).collect()
}

/// DIFF-072: a single-movie action used to rewrite the whole folder.
#[test]
fn a_movie_action_changes_only_that_movie() {
    let (_scratch, service) = seeded("one-movie");
    let apply = |args: Json| run(&service, "metadata.apply_movie", args);
    let done = apply(json!({
        "movie_id": 1, "media_root": "/a", "fields": { "title": "new" }, "replace": true,
        "episode": { "core": { "tmdb_id": 1399, "tmdb_season": 0, "tmdb_episode": 3, "episode_title": "E" } },
        "review": null,
    }));
    assert_eq!(done, json!({ "updated": 1, "movie_ids": [1] }));
    assert_eq!(
        column(&service, "title"),
        ["new", "old", "old", "old", "old"]
    );
    let episode = rows(&service, "SELECT tmdb_id, tmdb_type, tmdb_season, tmdb_episode, episode_title FROM movies WHERE id=1");
    assert_eq!(episode, [json!([1399, "tv", 0, 3, "E"])]);
    // DIFF-078: an exact match leaves the queue, a relaxed one enters it.
    assert_eq!(column(&service, "pending_review"), [0, 1, 1, 0, 0]);
    apply(json!({ "movie_id": 4, "media_root": "/a", "fields": {}, "review": "[2]" }));
    assert_eq!(column(&service, "review_candidates")[3], json!("[2]"));

    for (id, root, code) in [
        (3, "/a", ErrorCode::InvalidArguments),
        (5, "/a", ErrorCode::Conflict),
        (99, "/a", ErrorCode::NotFound),
        (1, "", ErrorCode::InvalidArguments),
    ] {
        let args = json!({ "movie_id": id, "media_root": root, "fields": { "title": "bad" } });
        fails(&service, "metadata.apply_movie", args, code);
    }
    assert!(!column(&service, "title").contains(&json!("bad")));
}

/// DIFF-077: an identifier of the replaced source kept opening the old match.
#[test]
fn a_merge_from_another_source_drops_the_old_identifiers() {
    let (_scratch, service) = seeded("source");
    let lease = acquire(&service, "/a", "metadata@1");
    let merge = |fields: Json| {
        let args = json!({ "media_root": "/a", "folder_levels": "x", "fields": fields });
        lease.run(&service, "metadata.apply_scraped", args)
    };
    merge(json!({ "title": "same" }));
    assert_eq!(
        column(&service, "tmdb_id")[0],
        json!(603),
        "no source named, nothing dropped"
    );
    let done = merge(json!({ "source": "bangumi", "bangumi_id": "9" }));
    assert_eq!(done, json!({ "updated": 3, "movie_ids": [1, 2, 4] }));
    let ids = "json_array(tmdb_id, bangumi_id, javdb_id, javdb_url)";
    let ids: Vec<_> = column(&service, ids)
        .iter()
        .map(|row| row.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids[0], r#"[null,"9","j","http://j"]"#, "tmdb was replaced");
    assert_eq!(ids[1], r#"[603,"9",null,null]"#, "javdatabase was replaced");
    assert_eq!(ids[3], r#"[5,"9",null,null]"#, "bangumi stayed");
}

#[test]
fn a_review_mark_covers_one_folder_level_and_no_extras() {
    let (_scratch, service) = seeded("mark");
    seed(
        &service,
        "UPDATE movies SET pending_review=0, review_candidates=NULL",
    );
    let lease = acquire(&service, "/a", "metadata@1");
    let args = json!({ "media_root": "/a", "folder_levels": "x", "review_json": "{}" });
    let done = lease.run(&service, "metadata.mark_pending_review", args);
    assert_eq!(done, json!({ "updated": 2 }));
    assert_eq!(column(&service, "pending_review"), [1, 1, 0, 0, 0]);
}

/// A match prepared before the user moved or re-sorted files must not land elsewhere.
#[test]
fn an_episode_match_skips_rows_outside_its_folder() {
    let (_scratch, service) = seeded("episodes");
    let lease = acquire(&service, "/a", "metadata@1");
    let entry = |id: i64| {
        let core = json!({ "tmdb_id": 1, "tmdb_season": 1, "tmdb_episode": id });
        json!({ "movie_id": id, "core": core })
    };
    let episodes: Vec<Json> = (1..=5).map(entry).collect();
    let args = json!({ "media_root": "/a", "folder_levels": "x", "episodes": episodes });
    let done = lease.run(&service, "metadata.match_episodes", args);
    assert_eq!(done, json!({ "updated": 3 }));
    assert_eq!(
        column(&service, "tmdb_episode"),
        [json!(1), json!(2), json!(null), json!(4), json!(null)]
    );
}

/// DIFF-008: the download finishes after the commit, when the choice may have changed.
#[test]
fn a_late_download_never_replaces_a_newer_cover() {
    let (_scratch, service) = seeded("late-cover");
    seed(&service, "UPDATE movies SET cover_remote='new' WHERE id=2");
    let args = |ids: Json| json!({ "media_root": "/a", "movie_ids": ids, "cover_remote": "u0", "cover_local": "k1" });
    let done = run(
        &service,
        "artwork.set_cover_local",
        args(json!([1, 2, 3, 5])),
    );
    assert_eq!(done, json!({ "updated": 1 }));
    assert_eq!(
        column(&service, "cover_local"),
        ["k1", "k0", "k0", "k0", "k0"]
    );
}

/// Only rescraping, which replaces everything, takes a cover that the user has chosen.
#[test]
fn diff_134_automatic_scraping_keeps_a_chosen_cover() {
    let (_scratch, service) = seeded("chosen-cover");
    seed(
        &service,
        "UPDATE movies SET cover_remote=NULL WHERE id=1;
         UPDATE movies SET cover_local='user-k0' WHERE id=2;",
    );
    let covers = || {
        let sql = "SELECT id, cover_remote, cover_local FROM movies WHERE id IN (1, 2, 4)";
        rows(&service, sql)
    };
    let scrape = |address: &str, replace: bool| {
        for id in [1, 2, 4] {
            let fields = json!({ "cover_remote": address, "source": "tmdb" });
            let args =
                json!({ "movie_id": id, "media_root": "/a", "fields": fields, "replace": replace });
            run(&service, "metadata.apply_movie", args);
        }
        let args = json!({
            "media_root": "/a", "movie_ids": [1, 2, 4], "cover_remote": address, "cover_local": "k1",
        });
        run(&service, "artwork.set_cover_local", args);
    };
    // The address that the user chose may be the one that is found.
    for address in ["u1", "u0"] {
        scrape(address, false);
        let expected = [
            json!([1, null, "k0"]),
            json!([2, "u0", "user-k0"]),
            json!([4, address, "k1"]),
        ];
        assert_eq!(covers(), expected, "{address}");
    }
    scrape("u1", true);
    assert_eq!(covers(), [1, 2, 4].map(|id| json!([id, "u1", "k1"])));
}

/// DIFF-030 and DIFF-085: extras and similar names are left alone.
#[test]
fn chosen_artwork_reaches_the_folder_and_nothing_else() {
    let (_scratch, service) = seeded("chosen");
    seed(&service, "INSERT INTO movies (id, path, code, media_root, folder_levels) VALUES (6,'/a/xz/6','6','/a','xz')");
    let folder = |name: &str| json!({ "media_root": "/a", "folder_levels": name, "cover_remote": "u1", "cover_local": "k1", "fanart_local": "f1" });
    assert_eq!(
        run(&service, "artwork.set_folder_cover", folder("x")),
        json!({ "updated": 3 })
    );
    assert_eq!(
        run(&service, "artwork.set_folder_backdrop", folder("x")),
        json!({ "updated": 3 })
    );
    let changed = |id: i64| {
        rows(
            &service,
            &format!("SELECT cover_remote, cover_local, fanart_local FROM movies WHERE id={id}"),
        )
        .remove(0)
    };
    for id in [1, 2, 4] {
        assert_eq!(changed(id), json!(["u1", "k1", "f1"]));
    }
    for id in [3, 5] {
        assert_eq!(changed(id), json!(["u0", "k0", null]));
    }
    assert_eq!(changed(6), json!([null, null, null]));
    assert_eq!(
        run(&service, "artwork.set_folder_cover", folder("_")),
        json!({ "updated": 0 })
    );

    let movie = |id: i64, remote: Json| {
        let args = json!({ "movie_id": id, "cover_local": "k2", "cover_remote": remote });
        run(&service, "artwork.set_movie_cover", args)
    };
    assert_eq!(movie(3, json!("u2")), json!({ "updated": 1 }));
    assert_eq!(changed(3), json!(["u2", "k2", null]));
    movie(5, json!(null));
    assert_eq!(changed(5)[1], json!("k2"));
}

const CACHED: &str = "SELECT code, data FROM javdb_cache";

/// The bytes come from Python's `json.dumps(…, ensure_ascii=False)`.
const PAGE: &str = r#"{"javdb_url": "http://j/1", "title": "片名", "dvd_id": "OLD-1", "director": "导演\"甲\"", "studio": "S", "series": "系列", "genre": "剧情, G", "actress": "演员一、演员二", "javdb_score": 8.0, "javdb_likes": 12, "release_date": null, "javdb_comments": ["一 / 1"]}"#;

fn page(code: &str) -> Json {
    json!({ "code": code, "data": serde_json::from_str::<Json>(PAGE).unwrap() })
}

/// The details page takes what `movies` has no column for from `javdb_cache`.
#[test]
fn a_scrape_stores_what_the_details_page_falls_back_to() {
    let (_scratch, service) = seeded("javdb-cache");
    let lease = acquire(&service, "/a", "metadata@1");
    let scraped = |more: Json| {
        let mut args =
            json!({ "media_root": "/a", "folder_levels": "x", "fields": { "title": "new" } });
        args.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        lease.run(&service, "metadata.apply_scraped", args)
    };
    scraped(json!({ "javdb_cache": page("1") }));
    assert_eq!(rows(&service, CACHED), [json!(["1", PAGE])]);
    let recent = "SELECT fetched_at = strftime('%Y-%m-%d %H:%M:%S', fetched_at)
                         AND abs(julianday('now') - julianday(fetched_at)) < 0.01 FROM javdb_cache";
    assert_eq!(
        rows(&service, recent),
        [json!([1])],
        "UTC, as Python writes it"
    );

    let detail = |id: i64, key: &str| {
        let found = service.writer().inspect(|conn| {
            Ok(mt_store::queries::detail::get_movie_detail(conn, id)
                .unwrap()
                .unwrap())
        });
        found
            .unwrap()
            .get(key)
            .map_or(String::new(), mt_store::py_json_dumps)
    };
    assert_eq!(detail(1, "title"), r#""new""#, "a stored column wins");
    for (key, expected) in [
        ("series", r#""系列""#),
        ("studio", r#""S""#),
        ("director", r#""导演\"甲\"""#),
        ("genre", r#""剧情, G""#),
        ("dvd_id", r#""OLD-1""#),
        ("actress", r#""演员一、演员二""#),
        ("javdb_score", "8.0"),
        ("javdb_comments", r#"["一 / 1"]"#),
        ("overview", r#""一 / 1""#),
    ] {
        assert_eq!(detail(1, key), expected, "{key}");
    }
    assert_eq!(detail(2, "series"), "", "another code");

    // Python keeps the table when it clears a library, and nothing else touches it.
    scraped(json!({}));
    scraped(json!({ "javdb_cache": null }));
    for reason in ["explicit_clear", "scraper_disabled"] {
        let args = json!({ "media_root": "/a", "reason": reason });
        lease.run(&service, "metadata.clear_scraped", args);
    }
    assert_eq!(rows(&service, CACHED), [json!(["1", PAGE])]);

    let movie = |cache: Json| {
        let args = json!({ "movie_id": 1, "media_root": "/a", "fields": {}, "javdb_cache": cache });
        run(&service, "metadata.apply_movie", args)
    };
    movie(json!({ "code": "1", "data": { "series": "二" } }));
    assert_eq!(
        rows(&service, CACHED),
        [json!(["1", r#"{"series": "二"}"#])]
    );
    movie(json!({ "code": "1", "data": {} }));
    assert!(rows(&service, CACHED).is_empty(), "javdb.py:81");
}

#[test]
fn a_failed_scrape_leaves_neither_the_movie_nor_the_cache() {
    let (_scratch, service) = seeded("javdb-rollback");
    let args = |id: i64, code: &str| json!({ "movie_id": id, "media_root": "/a", "fields": { "title": "new" }, "javdb_cache": page(code) });
    let entry = |args: Json| storage_api::BatchEntry {
        name: "metadata.apply_movie".to_owned(),
        args,
        scope: None,
        fence: None,
    };
    let batch = storage_api::BatchRequest::new(vec![entry(args(1, "1")), entry(args(99, "2"))]);
    assert_eq!(service.batch(&batch).unwrap_err().code, ErrorCode::NotFound);
    fails(
        &service,
        "metadata.apply_movie",
        args(1, ""),
        ErrorCode::InvalidArguments,
    );
    let other = storaged::auth::Caller::new("catalog", 1);
    let request = storage_api::CmdRequest::unfenced(args(1, "1"));
    let refused = service.dispatch_as(Some(&other), "metadata.apply_movie", &request);
    assert_eq!(refused.unwrap_err().code, ErrorCode::OwnerMismatch);

    assert!(rows(&service, CACHED).is_empty());
    assert!(!column(&service, "title").contains(&json!("new")));
}
