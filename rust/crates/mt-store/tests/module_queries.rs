//! The per-module read queries over a small two-library database.

use mt_store::queries::artwork::{artwork_references, artwork_source, is_registered_image};
use mt_store::queries::metadata::{
    episode_files, folder_movie_count, folder_representative, folders_below, matched_season,
    scrape_targets, scraper_plugin, scraper_plugins, stored_movie, FolderReach, MatchedSeason,
};
use mt_store::queries::playback::playback_source;
use mt_store::queries::scan::known_files;
use mt_store::queries::subtitles::subtitle_source;
use mt_store::queries::watcher::registered_libraries;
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
INSERT INTO library_settings (media_root, scraper, enabled) VALUES ('/a','auto',1), ('/b','none',0);
INSERT INTO scraper_plugins (name, version, label, entrypoint, class_name, installed_path,
                             enabled, builtin, deleted) VALUES
  ('mine', '1.0', 'Mine', 'p.py', 'P', '/data/p', 1, 0, 0),
  ('auto', '1.0', 'Auto', 'p.py', 'P', 'builtin/auto', 0, 1, 1);
"#;

fn with_store(check: impl FnOnce(&Connection)) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("browser.db");
    let (conn, _) = mt_store::open_and_migrate(&path).unwrap();
    conn.execute_batch(SEED).unwrap();
    drop(conn);
    let grant = ReadGrant::all_tables([
        "movies",
        "tags",
        "user_data",
        "javdb_cache",
        "library_settings",
        "scraper_plugins",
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

#[test]
fn a_scrape_visits_each_folder_once_in_id_order() {
    with_store(|conn| {
        let targets = scrape_targets(conn, "/a").unwrap();
        let ids: Vec<_> = targets.iter().filter_map(|row| row.id()).collect();
        assert_eq!(ids, [1, 2, 5]);
        assert_eq!(targets[0].fields().len(), 19);
    });
}

#[test]
fn a_season_merge_sees_files_and_matched_siblings() {
    with_store(|conn| {
        let files = episode_files(conn, "/a", "Show/S1").unwrap();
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
fn artwork_references_cover_every_movie_and_drop_empty_text() {
    with_store(|conn| {
        let mut seen = Vec::new();
        artwork_references(conn, |movie| {
            let texts = [
                Some(movie.path),
                movie.cover_local,
                movie.cover_remote,
                movie.fanart_local,
                movie.episode_still_local,
            ];
            seen.push(texts.map(|text| text.unwrap_or("-").to_owned()).join(" "));
        })
        .unwrap();
        assert_eq!(seen.len(), 7);
        for expected in [
            "/a/Show/S2/x1.mkv 0123456789abcdef https://x/c.jpg - -",
            "/a/Show/S1/sp/e.mkv /a/Show/S1/sp/poster.jpg - /a/Show/S1/sp/fanart.jpg \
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
