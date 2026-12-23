//! Watch progress, the watched tag and how the two stay consistent.

mod support;

use serde_json::{json, Value as Json};
use storaged::commands::user_state::has_user_data;
use storaged::{ErrorCode, Service};
use support::{fails, rows, run, seed, service, Scratch};

const SAVE: &str = "user_state.save_progress_with_watched";

fn with_movie(label: &str, values: &str) -> (Scratch, Service) {
    let scratch = Scratch::new(label);
    let service = service(&scratch);
    seed(
        &service,
        &format!(
            "INSERT INTO movies (id, path, code, folder_levels, media_root, content_role, duration) \
             VALUES (1, '/m/a/1.mkv', 'c', 'a', '/m', {values})"
        ),
    );
    (scratch, service)
}

fn state(service: &Service) -> Json {
    let sql = "SELECT u.playback_position_ticks, u.played, u.play_count, \
               u.last_played_date IS NOT NULL, \
               (SELECT COUNT(*) FROM tags WHERE movie_id=1 AND tag='watched') \
               FROM user_data u WHERE u.item_id='1'";
    rows(service, sql).pop().unwrap_or(Json::Null)
}

#[test]
fn ninety_percent_counts_as_watched() {
    let (_scratch, service) = with_movie("threshold", "'main', NULL");
    let save = |position: f64| {
        run(
            &service,
            SAVE,
            json!({ "movie_id": 1, "position": position, "duration": 1200.0 }),
        )
    };
    assert_eq!(
        save(30.0).to_string(),
        r#"{"ok":true,"played":false,"position":30.0,"duration":1200.0,"progress_percent":2.5}"#
    );
    assert_eq!(state(&service), json!([300_000_000, 0, 0, 0, 0]));
    save(60.0);
    assert_eq!(state(&service)[3], json!(0));
    save(60.5);
    assert_eq!(state(&service)[3], json!(1));
    let done = save(1080.0);
    assert_eq!(
        (&done["played"], &done["progress_percent"]),
        (&json!(true), &json!(100))
    );
    assert_eq!(state(&service), json!([0, 1, 1, 1, 1]));
    save(1080.0);
    assert_eq!(
        state(&service)[2],
        json!(1),
        "watching again does not count twice"
    );
}

#[test]
fn a_duration_that_must_be_minutes_is_read_as_minutes() {
    let (_scratch, service) = with_movie("minutes", "'main', 95");
    let saved = run(&service, SAVE, json!({ "movie_id": 1, "position": 5000.0 }));
    assert_eq!(
        (&saved["duration"], &saved["played"]),
        (&json!(5700.0), &json!(false))
    );
}

/// D14: a stored duration that is not an integer made the read fail, and the failure was
/// taken for "unknown movie".
#[test]
fn a_fractional_or_text_duration_still_saves_progress() {
    for (label, stored) in [("real", "95.5"), ("text", "'95.5'")] {
        let (_scratch, service) = with_movie(label, &format!("'main', {stored}"));
        let saved = run(&service, SAVE, json!({ "movie_id": 1, "position": 5000.0 }));
        assert_eq!(
            (&saved["ok"], &saved["duration"]),
            (&json!(true), &json!(5730.0)),
            "{label}"
        );
    }
}

#[test]
fn an_unknown_movie_and_a_special_are_answers_not_errors() {
    let (_scratch, service) = with_movie("special", "'special', NULL");
    let missing = run(&service, SAVE, json!({ "movie_id": 9, "position": 10.0 }));
    assert_eq!(missing, json!({ "ok": false, "error": "Movie not found" }));
    seed(&service, "INSERT INTO user_data (user_id, item_id, played, playback_position_ticks) VALUES ('web','1',1,5)");
    let ignored = run(
        &service,
        SAVE,
        json!({ "movie_id": 1, "position": 500.0, "duration": 600.0 }),
    );
    assert_eq!(ignored["ignored"], json!(true));
    assert_eq!(state(&service), json!([0, 0, 0, 0, 0]));
}

/// DIFF-018: Python removed the tag only, and `played` brought it back on the next read.
#[test]
fn unwatching_clears_the_state_that_would_bring_the_tag_back() {
    let watched =
        "INSERT OR REPLACE INTO user_data (user_id, item_id, played, playback_position_ticks) \
                   VALUES ('web','1',1,";
    let by_tag = (
        "catalog.tags.remove",
        json!({ "movie_id": 1, "tag": "watched" }),
    );
    let folder = json!({ "folder_levels": "a", "media_root": "/m", "add": false });
    let by_folder = ("catalog.folder.set_watched", folder);
    for (index, (command, args)) in [by_tag, by_folder].into_iter().enumerate() {
        let (_scratch, service) = with_movie(&format!("unwatch{index}"), "'main', 100");
        // 95 of 100 minutes is past the threshold, 30 is not.
        for (seconds, kept) in [(5700, 0), (1800, 1800)] {
            seed(
                &service,
                "INSERT OR IGNORE INTO tags (movie_id, tag) VALUES (1,'watched')",
            );
            seed(
                &service,
                &format!("{watched}{});", seconds * 10_000_000_i64),
            );
            run(&service, command, args.clone());
            let now = state(&service);
            assert_eq!(
                (&now[0], &now[1], &now[4]),
                (&json!(kept * 10_000_000_i64), &json!(0), &json!(0))
            );
        }
    }
}

#[test]
fn removing_another_tag_keeps_the_progress() {
    let (_scratch, service) = with_movie("favorite", "'main', 100");
    run(
        &service,
        SAVE,
        json!({ "movie_id": 1, "position": 95.0, "duration": 100.0 }),
    );
    assert_eq!(
        run(
            &service,
            "catalog.tags.add",
            json!({ "movie_id": 1, "tag": "favorite" })
        ),
        json!({ "added": true })
    );
    assert_eq!(
        run(
            &service,
            "catalog.tags.add",
            json!({ "movie_id": 1, "tag": "favorite" })
        ),
        json!({ "added": false })
    );
    assert_eq!(
        run(
            &service,
            "catalog.tags.remove",
            json!({ "movie_id": 1, "tag": "favorite" })
        ),
        json!({ "removed": 1 })
    );
    assert_eq!(state(&service), json!([0, 1, 1, 1, 1]));
}

/// DIFF-131: Python answered 500 to a tag for an unknown movie.
#[test]
fn nothing_is_written_for_an_unknown_movie() {
    let (_scratch, service) = with_movie("unknown", "'main', 100");
    let tag = |tag: &str| json!({ "movie_id": 9, "tag": tag });
    fails(
        &service,
        "catalog.tags.add",
        tag("favorite"),
        ErrorCode::NotFound,
    );
    for (name, args) in [
        ("catalog.tags.remove", tag("favorite")),
        ("catalog.tags.remove", tag("watched")),
        (
            "catalog.movie.edit",
            json!({ "movie_id": 9, "fields": { "title": "x" } }),
        ),
        ("catalog.movie.delete", json!({ "movie_id": 9 })),
        ("catalog.review.approve", json!({ "movie_id": 9 })),
        (SAVE, json!({ "movie_id": 9, "position": 99.0 })),
    ] {
        run(&service, name, args);
    }
    let left = "SELECT (SELECT COUNT(*) FROM movies), (SELECT COUNT(*) FROM tags), \
                (SELECT COUNT(*) FROM user_data)";
    assert_eq!(rows(&service, left), [json!([1, 0, 0])]);
}

/// DIFF-121: a row without user data gives way to one that has some.
#[test]
fn only_what_a_scan_cannot_find_again_is_user_data() {
    let scratch = Scratch::new("user-data");
    let service = service(&scratch);
    let scanned =
        "(1, '/m/a/1.mkv', 'c', '/m', 'One', 'One', '/m/a/poster.jpg', '/m/a/fanart.jpg', \
                   '{\"nfo\": {\"title\": \"From the NFO\"}}')";
    let changes = [
        ("", false),
        ("UPDATE movies SET title='From the NFO'", false),
        (
            "UPDATE movies SET title='Scraped', actress='A', scraper_source='tmdb', \
             cover_local='0123456789abcdef', cover_remote='https://img/1.jpg', \
             fanart_local='https://img/b.jpg'",
            false,
        ),
        // Playback started and stopped at once.
        ("INSERT INTO user_data (user_id, item_id) VALUES ('web', '1')", false),
        ("INSERT INTO user_data (user_id, item_id, played) VALUES ('web', '11', 1)", false),
        ("INSERT INTO categories (name, movie_ids) VALUES ('x', '[11, 2]'), ('y', 'broken')", false),
        ("INSERT INTO user_data (user_id, item_id, playback_position_ticks) VALUES ('web', '1', 9)", true),
        ("INSERT INTO user_data (user_id, item_id, played) VALUES ('other', '1', 1)", true),
        ("INSERT INTO tags (movie_id, tag) VALUES (1, 'favorite')", true),
        ("INSERT INTO categories (name, movie_ids) VALUES ('y', 'broken'), ('x', '[2, 1]')", true),
        ("UPDATE movies SET cover_local='0123456789abcdef'", true),
        ("UPDATE movies SET fanart_local='0123456789abcdef'", true),
        ("UPDATE movies SET title='Edited'", true),
        ("UPDATE movies SET title='Edited', local_metadata='broken'", true),
        ("UPDATE movies SET actress='Edited'", true),
    ];
    for (change, expected) in changes {
        seed(
            &service,
            &format!(
                "DELETE FROM movies; DELETE FROM user_data; DELETE FROM categories; \
                 INSERT INTO movies (id, path, code, media_root, title, clean_title, \
                     cover_local, fanart_local, local_metadata) VALUES {scanned}; {change};"
            ),
        );
        let found = service.writer().immediate(|tx| has_user_data(tx, 1));
        assert_eq!(found, Ok(expected), "{change}");
    }
}
