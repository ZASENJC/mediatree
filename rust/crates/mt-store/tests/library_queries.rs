//! `queries::library`：在一个小库上核对每条查询。

use mt_store::queries::library::{
    duplicate_groups, episode_gaps, health_movies, movie_titles, movies_by_ids,
    stored_library_scrapers, HealthIssue,
};
use mt_store::queries::search_movies;
use mt_store::{open_readonly, ReadGrant};
use rusqlite::Connection;

const SEED: &str = r#"
INSERT INTO library_settings (media_root, scraper, enabled) VALUES
  ('/a','auto',1), ('/jav','javdatabase',1), ('/raw','none',1);
INSERT INTO movies (id, path, code, title, clean_title, folder_levels, media_root, content_role,
    tmdb_id, tmdb_type, tmdb_season, tmdb_episode, episode_number, scraper_source,
    cover_local, cover_remote, pending_review, updated_at) VALUES
  (1,'/a/M/m1.mkv','m1','黑客帝国','Matrix','M','/a','main',603,'movie',NULL,NULL,NULL,'tmdb','c.jpg',NULL,0,'2026-01-01'),
  (2,'/a/M/m2.mkv','m2','黑客帝国','Matrix','M','/a','main',603,'movie',NULL,NULL,NULL,'tmdb',NULL,'http://c',0,'2026-01-03'),
  (3,'/a/S/1.mkv','S-01','剧','Show','S','/a','main',9,'tv',1,1,1,'tmdb','c.jpg',NULL,0,'2026-01-02'),
  (4,'/a/S/1b.mkv','S-01','剧','Show','S','/a','main',9,'tv',1,1,1,'tmdb','c.jpg',NULL,0,'2026-01-02'),
  (5,'/a/S/4.mkv','S-01','剧','Show','S','/a','main',9,'tv',1,4,4,'tmdb','c.jpg',NULL,0,'2026-01-02'),
  (6,'/a/S/sp/2.mkv','S-01','剧','Show','S/sp','/a','special',9,'tv',1,2,2,'tmdb',NULL,NULL,1,'2026-01-02'),
  (7,'/a/D/a 01.mkv','a 01','A','A','D','/a','main',NULL,NULL,NULL,NULL,1,NULL,NULL,NULL,0,'2026-01-02'),
  (8,'/a/D/b 05.mkv','b 05','B','B','D','/a','main',NULL,NULL,NULL,NULL,5,NULL,NULL,NULL,1,'2026-01-02'),
  (9,'/a/Z/z1.mkv','z1','Z','Z','Z','/a','main',9,'tv',0,1,1,'tmdb','c.jpg',NULL,0,'2026-01-02'),
  (10,'/a/Z/z9.mkv','z9','Z','Z','Z','/a','main',9,'tv',0,9,9,'tmdb','c.jpg',NULL,0,'2026-01-02'),
  (11,'/jav/x.mp4','ABP-123','x','x','','/jav','main',NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,0,'2026-01-02'),
  (12,'/jav/y.mp4','abp-123','y','y','','/jav','main',NULL,NULL,NULL,NULL,NULL,'javdatabase','c',NULL,0,'2026-01-02'),
  (13,'/raw/r.mkv','r','r','r','','/raw','main',NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,0,'2026-01-02');
INSERT INTO tags (movie_id, tag) VALUES (2,'favorite');
"#;

fn with_store(check: impl FnOnce(&Connection)) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("browser.db");
    let (conn, _) = mt_store::open_and_migrate(&path).unwrap();
    conn.execute_batch(SEED).unwrap();
    drop(conn);
    let grant = ReadGrant::all_tables(["movies", "tags", "user_data", "library_settings"]);
    let store = open_readonly(&path, grant).unwrap();
    check(store.connection());
}

#[test]
fn titles_cover_main_content_in_search_order() {
    with_store(|conn| {
        let titles = movie_titles(conn).unwrap();
        let ids: Vec<i64> = titles.iter().map(|movie| movie.id).collect();
        assert_eq!(ids, [2, 3, 4, 5, 7, 8, 9, 10, 11, 12, 13, 1]);
        assert_eq!(
            (titles[0].title.as_str(), titles[0].display_title.as_str()),
            ("黑客帝国", "")
        );
    });
}

#[test]
fn rows_by_id_equal_the_search_rows() {
    with_store(|conn| {
        let searched = search_movies(conn, "黑客", "", 100, 0, "").unwrap().movies;
        assert_eq!(movies_by_ids(conn, &[2, 1]).unwrap(), searched);
        let reversed: Vec<_> = searched.into_iter().rev().collect();
        assert_eq!(movies_by_ids(conn, &[1, 404, 2]).unwrap(), reversed);
        assert!(movies_by_ids(conn, &[]).unwrap().is_empty());
    });
}

#[test]
fn many_ids_are_split_into_batches() {
    with_store(|conn| {
        let mut ids: Vec<i64> = (1_000..41_000).collect();
        ids.insert(0, 13);
        ids.push(1);
        let movies = movies_by_ids(conn, &ids).unwrap();
        let found: Vec<_> = movies.iter().filter_map(|movie| movie.id()).collect();
        assert_eq!(found, [13, 1]);
    });
}

#[test]
fn stored_scraper_names_are_not_normalised() {
    with_store(|conn| {
        let mut stored = stored_library_scrapers(conn).unwrap();
        stored.sort();
        let names: Vec<_> = stored
            .iter()
            .map(|(root, scraper)| (root.as_str(), scraper.as_deref()))
            .collect();
        assert_eq!(
            names,
            [
                ("/a", Some("auto")),
                ("/jav", Some("javdatabase")),
                ("/raw", Some("none"))
            ]
        );
    });
}

#[test]
fn duplicates_need_the_same_tmdb_entry_or_a_reliable_code() {
    with_store(|conn| {
        let (total, groups) = duplicate_groups(conn, "/a", 10).unwrap();
        let shown: Vec<(&str, Vec<i64>)> = groups
            .iter()
            .map(|group| {
                let ids = group.movies.iter().map(|movie| movie.id).collect();
                (group.key.as_str(), ids)
            })
            .collect();
        assert_eq!(total, 2);
        assert_eq!(
            shown,
            [
                ("tmdb:movie:603", vec![1, 2]),
                ("tmdb:tv:9:s1e1", vec![3, 4])
            ]
        );
        let (total, groups) = duplicate_groups(conn, "/jav", 10).unwrap();
        assert_eq!((total, groups[0].key.as_str()), (1, "code:ABP-123"));

        let (total, groups) = duplicate_groups(conn, "/a", 1).unwrap();
        assert_eq!((total, groups.len()), (2, 1), "总数不受条目上限影响");
        assert_eq!(duplicate_groups(conn, "/a", 0).unwrap(), (2, Vec::new()));
    });
}

#[test]
fn gaps_are_found_per_season_and_per_show() {
    with_store(|conn| {
        let (total, gaps) = episode_gaps(conn, "/a", 10).unwrap();
        assert_eq!((total, gaps.len()), (1, 1), "特别季和同目录的不同剧不算");
        assert_eq!(gaps[0].present, [1, 4]);
        assert_eq!(
            (
                gaps[0].folder.as_str(),
                gaps[0].title.as_str(),
                gaps[0].season
            ),
            ("S", "剧", Some(1))
        );
        assert_eq!(episode_gaps(conn, "/a", 0).unwrap(), (1, Vec::new()));
    });
}

#[test]
fn listed_issues_skip_specials_and_libraries_without_a_scraper() {
    with_store(|conn| {
        let ids = |root: &str, issue| -> (i64, Vec<i64>) {
            let (total, movies) = health_movies(conn, root, issue, 10).unwrap();
            (total, movies.iter().map(|movie| movie.id).collect())
        };
        assert_eq!(ids("/a", HealthIssue::Unscraped), (1, vec![7]));
        assert_eq!(ids("/a", HealthIssue::PendingReview), (1, vec![8]));
        assert_eq!(ids("/a", HealthIssue::MissingCover), (2, vec![7, 8]));
        assert_eq!(ids("/raw", HealthIssue::Unscraped), (0, vec![]));
        assert_eq!(ids("/raw", HealthIssue::MissingCover), (1, vec![13]));
        assert_eq!(
            health_movies(conn, "/a", HealthIssue::MissingCover, 1)
                .unwrap()
                .1
                .len(),
            1
        );
    });
}
