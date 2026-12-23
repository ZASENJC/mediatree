//! The per-module read queries over a small two-library database.

use mt_store::queries::artwork::{artwork_references, artwork_source, is_registered_image};
use mt_store::queries::metadata::{
    episode_files, folder_movie_count, folder_representative, folders_below, matched_season,
    movie_artwork, scrape_targets, scraper_plugin, scraper_plugins, stored_movie,
    untitled_episodes, FolderReach, MatchedSeason,
};
use mt_store::queries::playback::playback_source;
use mt_store::queries::scan::{known_files, movies_in_use};
use mt_store::queries::subtitles::subtitle_source;
use mt_store::queries::watcher::registered_libraries;
use mt_store::queries::{
    find_folder_backdrop, get_folder_specials, get_movies, get_recent_watched, valid_scraper,
    MovieQuery, ScraperAvailability,
};
use mt_store::{open_readonly, ReadGrant};
use rusqlite::Connection;

const SEED: &str = r#"
INSERT INTO movies (id, path, code, title, folder_levels, media_root, content_role,
                    tmdb_season, tmdb_episode, external_audio_tracks, javdb_thumbnails) VALUES
  (1, '/a/Show/S2/x1.mkv', 'x1', 'X', 'Show/S2', '/a', 'main', NULL, NULL, NULL, NULL),
  (2, '/a/Show/S1/a1.mkv', 'a1', 'A', 'Show/S1', '/a', 'main', 1, 1, NULL, NULL),
  (3, '/a/Show/S1/a2.mkv', 'a2', 'B', 'Show/S1', '/a', 'main', 1, 2, NULL, NULL),
  (4, '/a/Show/S1/sp/e.mkv', 'e', 'E', 'Show/S1/sp', '/a', 'special', 1, 9, NULL, NULL),
  (5, '/a/Sh_w/f.mkv', 'f', 'F', 'Sh_w', '/a', 'main', NULL, NULL, NULL, NULL),
  (6, '/a/root.mkv', 'r', '', '', '/a', 'main', NULL, NULL, '[{"path":"/a/root.mka"}]',
   '["https://x/1.jpg","https://x/2.jpg"]'),
  (7, '/b/Show/S1/a1.mkv', 'a1', 'A', 'Show/S1', '/b', 'main', 1, 1, NULL, NULL);
UPDATE movies SET cover_local='0123456789abcdef', cover_remote='https://x/c.jpg' WHERE id=1;
UPDATE movies SET cover_local='/a/Show/S1/sp/poster.jpg', fanart_local='/a/Show/S1/sp/fanart.jpg',
                  episode_still='', episode_still_local='/a/Show/S1/sp/e.jpg' WHERE id=4;
UPDATE movies SET tmdb_id=5, tmdb_type='tv' WHERE id IN (2, 4);
INSERT INTO javdb_cache (code, data) VALUES
  ('x1', '{"cover_remote":"https://x/cached.jpg"}'), ('a1', '{"cover_remote":"https://x/cached.jpg"}'),
  ('a2', '{"title":"B"}'), ('e', '{"cover_remote":"https://x/special.jpg"}');
INSERT INTO library_settings (media_root, scraper, enabled) VALUES ('/a','auto',1), ('/b','none',0);
INSERT INTO scraper_plugins (name, version, label, entrypoint, class_name, installed_path,
                             enabled, builtin, deleted) VALUES
  ('mine', '1.0', 'Mine', 'p.py', 'P', '/data/p', 1, 0, 0),
  ('auto', '1.0', 'Auto', 'p.py', 'P', 'builtin/auto', 0, 1, 1);
"#;

fn with_store(check: impl FnOnce(&Connection)) {
    with_changed_store("", check);
}

fn with_changed_store(change: &str, check: impl FnOnce(&Connection)) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("browser.db");
    let (conn, _) = mt_store::open_and_migrate(&path).unwrap();
    conn.execute_batch(SEED).unwrap();
    conn.execute_batch(change).unwrap();
    drop(conn);
    let grant = ReadGrant::all_tables([
        "movies",
        "tags",
        "user_data",
        "javdb_cache",
        "library_settings",
        "scraper_plugins",
        "categories",
    ]);
    let store = open_readonly(&path, grant).unwrap();
    check(store.connection());
}

#[test]
fn folders_are_scoped_to_one_library_and_skip_specials() {
    with_store(|conn| {
        let count = |folder, reach| folder_movie_count(conn, "/a", folder, reach).unwrap();
        assert_eq!(count("Show", FolderReach::Exact), 0);
        assert_eq!(count("Show", FolderReach::Below), 3);
        assert_eq!(count("Show/S1", FolderReach::Subtree), 2);
        assert_eq!(
            folders_below(conn, "/a", "Show").unwrap(),
            ["Show/S1", "Show/S2"]
        );
        let first = |folder, reach| {
            let row = folder_representative(conn, "/a", folder, reach).unwrap();
            row.and_then(|row| row.id())
        };
        assert_eq!(first("Show", FolderReach::Subtree), Some(2));
        assert_eq!(first("Show/S2", FolderReach::Exact), Some(1));
        assert_eq!(first("Show/S1/sp", FolderReach::Subtree), None);
    });
}

#[test]
fn a_wildcard_in_a_folder_name_is_literal() {
    with_store(|conn| {
        let count = |reach| folder_movie_count(conn, "/a", "Sh_w", reach).unwrap();
        assert_eq!(count(FolderReach::Subtree), 1);
        assert_eq!(count(FolderReach::Below), 0);
    });
}

// DIFF-114
#[test]
fn a_scrape_sees_every_movie_of_a_library_page_by_page() {
    with_store(|conn| {
        let page = |after, limit| scrape_targets(conn, "/a", after, limit).unwrap();
        let ids =
            |rows: &[mt_store::Row]| rows.iter().filter_map(|row| row.id()).collect::<Vec<_>>();
        // 4 is an extra, 6 lies directly under the root (DIFF-122) and 7 is in another library.
        assert_eq!(ids(&page(0, 100)), [1, 2, 3, 5, 6]);
        assert_eq!(ids(&page(0, 2)), [1, 2]);
        assert_eq!(ids(&page(2, 2)), [3, 5]);
        assert!(page(6, 2).is_empty());
        let row = &page(0, 1)[0];
        assert_eq!(row.fields().len(), 20);
        assert!(row.get("scraper_source").is_some());
    });
}

// DIFF-119
#[test]
fn an_untitled_episode_knows_the_season_of_its_folder() {
    with_store(|conn| {
        // 4 is an extra; the others are not matched to a series.
        let rows = untitled_episodes(conn, 30).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id(), Some(2));
        assert_eq!(rows[0].integer("folder_season"), Some(1));
    });
    for (change, expected) in [
        // It may be a placeholder.
        ("episode_title='第 1 集'", 1),
        ("episode_title='启程'", 0),
        ("folder_levels=NULL", 1),
        ("folder_levels=''", 1),
        ("folder_levels='.'", 1),
    ] {
        with_changed_store(&format!("UPDATE movies SET {change} WHERE id=2"), |conn| {
            let rows = untitled_episodes(conn, 30).unwrap();
            assert_eq!(rows.len(), expected, "{change}");
        });
    }
}

#[test]
fn the_current_cover_may_come_from_the_javdatabase_cache() {
    with_store(|conn| {
        let artwork = |id| {
            let row = movie_artwork(conn, id).unwrap()?;
            assert_eq!(row.fields().len(), 3);
            let text = |name| row.text(name).map(str::to_owned);
            Some((
                row.integer("tmdb_id"),
                text("tmdb_type"),
                text("cover_remote"),
            ))
        };
        let url = |name: &str| Some(format!("https://x/{name}.jpg"));
        assert_eq!(
            artwork(1),
            Some((None, None, url("c"))),
            "the row's own cover"
        );
        assert_eq!(
            artwork(2),
            Some((Some(5), Some("tv".to_owned()), url("cached")))
        );
        assert_eq!(artwork(3), Some((None, None, None)), "neither has one");
        assert_eq!(artwork(4), Some((None, None, url("special"))), "a special");
        assert_eq!(artwork(99), None);
    });
}

#[test]
fn a_season_merge_sees_files_and_matched_siblings() {
    with_store(|conn| {
        let files = episode_files(conn, "/a", "Show/S1", FolderReach::Subtree).unwrap();
        assert_eq!(files.iter().map(|file| file.id).collect::<Vec<_>>(), [2, 3]);
        let matched = |folder| matched_season(conn, "/a", folder).unwrap();
        let expected = |episodes, season| MatchedSeason { episodes, season };
        assert_eq!(matched("Show/S1"), expected(2, Some(1)));
        assert_eq!(matched("Show/S2"), expected(0, None));
        let row = stored_movie(conn, 4).unwrap().unwrap();
        assert_eq!(row.text("content_role"), Some("special"));
        assert!(stored_movie(conn, 99).unwrap().is_none());
    });
}

// DIFF-122
#[test]
fn the_root_of_a_library_has_three_spellings() {
    for stored in ["NULL", "''", "'.'"] {
        with_changed_store(
            &format!("UPDATE movies SET folder_levels={stored} WHERE id=6"),
            |conn| {
                let ids = |folder: &str, reach| {
                    let files = episode_files(conn, "/a", folder, reach).unwrap();
                    files.iter().map(|file| file.id).collect::<Vec<_>>()
                };
                for folder in ["", "."] {
                    assert_eq!(ids(folder, FolderReach::Exact), [6], "{stored}");
                    assert_eq!(ids(folder, FolderReach::Subtree), [6], "{stored}");
                }
            },
        );
    }
}

#[test]
fn hidden_builtins_stay_visible_to_the_plugin_service() {
    with_store(|conn| {
        let plugins = scraper_plugins(conn).unwrap();
        let names: Vec<_> = plugins.iter().map(|plugin| plugin.name.as_str()).collect();
        assert_eq!(names, ["auto", "mine"]);
        assert!(plugins[0].builtin && plugins[0].deleted && !plugins[0].enabled);
        assert_eq!(scraper_plugin(conn, "mine").unwrap().unwrap(), plugins[1]);
        assert!(scraper_plugin(conn, "gone").unwrap().is_none());
    });
}

// DIFF-014: a Python plugin that was switched on before the upgrade cannot be chosen.
#[test]
fn python_plugins_are_not_available() {
    let wasm = "UPDATE scraper_plugins SET entrypoint='mine.wasm' WHERE name='mine'";
    for (change, enabled) in [("", &[][..]), (wasm, &["mine"])] {
        with_changed_store(change, |conn| {
            let available = ScraperAvailability::load(conn, true).unwrap();
            assert_eq!(available.enabled_plugins, enabled);
            assert_eq!(available.disabled_builtins, ["auto"]);
            let scraper = valid_scraper(Some("mine"), &available);
            assert_eq!(scraper == "mine", !enabled.is_empty());
        });
    }
}

#[test]
fn media_modules_get_the_file_and_its_decorated_fields() {
    with_store(|conn| {
        let playback = playback_source(conn, 6).unwrap().unwrap();
        assert_eq!(playback.path, "/a/root.mkv");
        assert_eq!(playback.external_audio_tracks.len(), 1);
        assert_eq!(
            playback_source(conn, 3).unwrap().unwrap().tmdb_episode,
            Some(2)
        );
        let subtitles = subtitle_source(conn, 6).unwrap().unwrap();
        assert_eq!(
            (subtitles.title.as_str(), subtitles.code.as_str()),
            ("", "r")
        );
        let artwork = artwork_source(conn, 6).unwrap().unwrap();
        assert_eq!(artwork.thumbnails, ["https://x/1.jpg", "https://x/2.jpg"]);
        assert_eq!(artwork.cover_local, None);
        assert!(artwork_source(conn, 99).unwrap().is_none());
    });
}

#[test]
fn scan_and_watcher_read_their_libraries() {
    with_store(|conn| {
        assert_eq!(known_files(conn, "/a").unwrap().len(), 6);
        assert_eq!(known_files(conn, "/b").unwrap()[0].id, 7);
        let libraries = registered_libraries(conn).unwrap();
        let found: Vec<_> = libraries
            .iter()
            .map(|library| (library.media_root.as_str(), library.enabled))
            .collect();
        assert_eq!(found, [("/a", true), ("/b", false)]);
    });
}

#[test]
fn what_the_user_has_done_puts_a_movie_in_use() {
    let conn = Connection::open_in_memory().unwrap();
    mt_store::migrate(&conn).unwrap();
    conn.execute_batch(
        "INSERT INTO movies (id, path, code) VALUES
           (1, '/1', ''), (2, '/2', ''), (3, '/3', ''), (4, '/4', ''), (5, '/5', ''),
           (6, '/6', ''), (7, '/7', '');
         INSERT INTO user_data (user_id, item_id, playback_position_ticks, play_count, played)
           VALUES ('u', '1', 10, 0, 0), ('u', '2', 0, 0, 1), ('u', '3', 0, 0, 0);
         INSERT INTO tags (movie_id, tag) VALUES (4, 'favorite');
         INSERT INTO categories (name, movie_ids) VALUES
           ('A', '[5, \"6\", null]'), ('B', 'broken'), ('C', NULL);",
    )
    .unwrap();
    assert_eq!(movies_in_use(&conn).unwrap(), [1, 2, 4, 5, 6].into());
}

// DIFF-101
/// `LIKE` ignores the case of ASCII letters, so `anime/…` showed up in `Anime`.
#[test]
fn a_folder_that_differs_only_in_case_is_another_folder() {
    let conn = Connection::open_in_memory().unwrap();
    mt_store::migrate(&conn).unwrap();
    conn.execute_batch(
        "INSERT INTO movies (id, path, code, media_root, folder_levels, tmdb_id, tmdb_type,
                             episode_number, content_role, special_parent_levels, created_at) VALUES
           (1, '/m/anime/S1/1.mkv', '1', '/m', 'anime/S1', 11, 'tv', 1, 'main', NULL, '2024'),
           (2, '/m/Anime/S2/1.mkv', '1', '/m', 'Anime/S2', 12, 'tv', 1, 'main', NULL, '2024'),
           (3, '/m/Anime/S1/1.mkv', '1', '/m', 'Anime/S1', 13, 'tv', 1, 'main', NULL, '2024'),
           (4, '/m/anime/S1/sp/x.mkv', 'x', '/m', 'anime/S1/sp', NULL, NULL, NULL, 'special', 'anime/S1', '2024'),
           (5, '/m/Anime/S1/sp/x.mkv', 'x', '/m', 'Anime/S1/sp', NULL, NULL, NULL, 'special', 'Anime/S1', '2024'),
           (6, '/n/Loose/1.mkv', '1', '/n', '', NULL, 'tv', 1, 'main', NULL, '2024'),
           (7, '/n/Loose/2.mkv', '2', '/n', '', NULL, 'tv', 2, 'main', NULL, '2024'),
           (8, '/n/Loose/3.mkv', '3', '/n', '', NULL, 'tv', 3, 'main', NULL, '2024');
         INSERT INTO user_data (user_id, item_id, played, last_played_date)
           VALUES ('web', '6', 1, datetime('now')), ('web', '7', 1, datetime('now'));",
    )
    .unwrap();
    assert_eq!(
        folders_below(&conn, "/m", "Anime").unwrap(),
        ["Anime/S1", "Anime/S2"]
    );
    assert_eq!(
        folder_movie_count(&conn, "/m", "Anime", FolderReach::Subtree).unwrap(),
        2
    );
    let ids = |rows: &[mt_store::Row]| {
        rows.iter()
            .filter_map(mt_store::Row::id)
            .collect::<Vec<_>>()
    };
    let query = MovieQuery {
        folder: "Anime".to_owned(),
        ..MovieQuery::default()
    };
    let page = get_movies(&conn, &query).unwrap();
    assert_eq!(
        (page.total, ids(&page.movies)),
        (2, vec![2, 3]),
        "ties keep id order"
    );
    let specials = get_folder_specials(&conn, "Anime", "/m", true).unwrap();
    assert_eq!(ids(&specials.movies), [5]);
    // The lowest id wins, as in Python, not the first name.
    for root in ["/m", ""] {
        let backdrop = find_folder_backdrop(&conn, "Anime", root).unwrap().unwrap();
        assert_eq!(backdrop.tmdb_id, Some(12));
    }
    // Files without a folder are one season when they share a directory.
    let recent = get_recent_watched(&conn, "/n", 10, 0).unwrap();
    assert_eq!(ids(&recent.movies), [8]);
}

/// Members may be text, as SQLite compared them for Python. DIFF-025: a category without a
/// movie lists nothing instead of everything.
#[test]
fn a_category_lists_exactly_its_movies() {
    let cases: [(&str, &[i64]); 9] = [
        (r#"["1", "x"]"#, &[1]),
        (
            r#"[2, " 1 ", "3.0", 5.0, 1.5, null, [6], "６"]"#,
            &[1, 2, 3, 5],
        ),
        ("[4]", &[]),
        (r#"["x"]"#, &[]),
        ("[999999]", &[]),
        ("[]", &[]),
        ("null", &[]),
        ("damaged", &[]),
        (r#"{"1": 1}"#, &[]),
    ];
    let stored = cases.map(|(members, _)| format!("('c', '{members}')"));
    let stored = stored.join(",");
    let insert = format!("INSERT INTO categories (name, movie_ids) VALUES {stored}");
    with_changed_store(&insert, |conn| {
        for (category_id, (members, expected)) in (1..).zip(cases) {
            let query = MovieQuery {
                category_id,
                ..MovieQuery::default()
            };
            let page = get_movies(conn, &query).unwrap();
            let ids = page.movies.iter().filter_map(|movie| movie.integer("id"));
            let mut ids: Vec<_> = ids.collect();
            ids.sort_unstable();
            assert_eq!(ids, expected, "{members}");
            assert_eq!(page.total, expected.len() as i64, "{members}");
        }
    });
}

#[test]
fn artwork_references_cover_every_movie_and_drop_empty_text() {
    with_store(|conn| {
        let mut seen = Vec::new();
        artwork_references(conn, |movie| {
            let texts = [
                Some(movie.path),
                movie.cover_local,
                movie.cover_remote,
                movie.fanart_local,
                movie.episode_still,
                movie.episode_still_local,
            ];
            seen.push(texts.map(|text| text.unwrap_or("-").to_owned()).join(" "));
        })
        .unwrap();
        assert_eq!(seen.len(), 7);
        for expected in [
            "/a/Show/S2/x1.mkv 0123456789abcdef https://x/c.jpg - - -",
            "/a/Show/S1/sp/e.mkv /a/Show/S1/sp/poster.jpg - /a/Show/S1/sp/fanart.jpg - \
             /a/Show/S1/sp/e.jpg",
        ] {
            assert!(seen.iter().any(|movie| movie == expected), "{seen:#?}");
        }
    });
}

#[test]
fn only_an_absolute_path_recorded_in_the_same_library_is_registered() {
    with_store(|conn| {
        let registered = |root: &str, path: &str| is_registered_image(conn, root, path).unwrap();
        for name in ["poster.jpg", "fanart.jpg", "e.jpg"] {
            assert!(registered("/a", &format!("/a/Show/S1/sp/{name}")), "{name}");
        }
        assert!(!registered("/b", "/a/Show/S1/sp/poster.jpg"));
        assert!(!registered("/a", "/a/Show/S1/sp/other.jpg"));
        assert!(!registered("/a", "/a/Show/S1/sp/../sp/poster.jpg"));
        assert!(!registered("/a", "0123456789abcdef"));
        assert!(!registered("/a", ""));
    });
}
