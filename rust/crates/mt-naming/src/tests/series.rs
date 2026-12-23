//! DIFF-122: episodes in the root of a library.

use crate::{episode_names, library_title, EpisodeName};

fn read(files: &[&str]) -> Vec<Option<(String, Option<i64>, u32)>> {
    let read = |name: EpisodeName| (name.title, name.season, name.episode);
    let names = episode_names(files, "auto").into_iter();
    names.map(|name| name.map(read)).collect()
}

#[test]
fn diff_122_a_marked_episode_names_its_series() {
    for (file, title, season, episode) in [
        ("某部剧.S01E02.1080p.mkv", "某部剧", Some(1), 2),
        ("某部剧 S02E05 启程.mkv", "某部剧", Some(2), 5),
        ("Show.S00E01.mkv", "Show", Some(0), 1),
        (
            "Show.S01E05.2020.1080p.WEB.x264-GRP.mkv",
            "Show",
            Some(1),
            5,
        ),
        ("Show 2x05.mkv", "Show", Some(2), 5),
        ("某部剧 第2季 第3集.mkv", "某部剧", Some(2), 3),
        ("某部剧 第3集 归来.mkv", "某部剧", None, 3),
        (
            "[ANi] 葬送的芙莉莲 - 05 [1080P].mkv",
            "葬送的芙莉莲",
            None,
            5,
        ),
        ("[组] 某部剧 S2 - 05 [1080p].mkv", "某部剧", Some(2), 5),
        ("[组] 某部剧 [05][1080P].mkv", "某部剧", None, 5),
        ("Show [tmdbid=tv:1399] S01E02.mkv", "Show", Some(1), 2),
        // The title of the episode is not that of the series.
        ("S01E02.mkv", "", Some(1), 2),
        ("S01E02 启程.mkv", "", Some(1), 2),
        ("S01E02 - The Pilot.1080p.mkv", "", Some(1), 2),
        ("第1季第2集.mkv", "", Some(1), 2),
        ("某部剧第二季第3集.mkv", "某部剧", Some(2), 3),
        ("[组] 某部剧第2季 - 05 [1080p].mkv", "某部剧", Some(2), 5),
        ("Show Season 2 EP05.mkv", "Show", Some(2), 5),
        ("EP05.mkv", "", None, 5),
    ] {
        let expected = Some((title.to_owned(), season, episode));
        assert_eq!(read(&[file]), [expected], "{file}");
    }
}

#[test]
fn diff_122_files_that_count_are_episodes() {
    for (files, title) in [
        (["某部剧 - 01.mkv", "某部剧 - 02.mkv"], "某部剧"),
        (["某部剧 01.mkv", "某部剧 02 归来.mkv"], "某部剧"),
        (["某部剧.01.2020.mkv", "某部剧.02.2020.mkv"], "某部剧"),
        (["01.mkv", "02.mkv"], ""),
        (["01 启程.mkv", "02 归来.mkv"], ""),
        (["[组] 01 [1080P].mkv", "[组] 02 [1080P].mkv"], ""),
    ] {
        let expected = [1, 2].map(|number| Some((title.to_owned(), None, number)));
        assert_eq!(read(&files), expected, "{files:?}");
    }
    let long: Vec<_> = (8..=12)
        .map(|number| format!("某部剧 {number}.mkv"))
        .collect();
    assert!(episode_names(&long, "auto").iter().all(Option::is_some));
}

#[test]
fn diff_122_films_are_no_episodes() {
    for files in [
        &["Toy Story 2.mkv", "Toy Story 3.mkv"][..],
        &["Ocean's 11.mkv", "Ocean's 12.mkv", "Ocean's 13.mkv"],
        &["Rocky 1.mkv", "Rocky 2.mkv", "Rocky 3.mkv", "Rocky 4.mkv"],
        &["01. Iron Man (2008).mkv", "02. Thor (2011).mkv"],
        &["Kill.Bill.Vol.1.2003.mkv", "Kill.Bill.Vol.2.2004.mkv"],
        &["沙丘 (2021).mkv", "沙丘 (1984).mkv"],
        &["某部剧 01.mkv"],
        // Two versions of one file.
        &["某片 01.mkv", "某片 01 4K.mkv"],
    ] {
        assert!(read(files).iter().all(Option::is_none), "{files:?}");
    }
}

#[test]
fn diff_122_films_and_episodes_may_share_the_root() {
    let files = [
        "沙丘 (2021).mkv",
        "某部剧 - 01.mkv",
        "Show.S01E01.mkv",
        "某部剧 - 02.mkv",
    ];
    let titles = read(&files).into_iter();
    let titles: Vec<_> = titles.map(|name| name.map(|(title, ..)| title)).collect();
    let expected = [None, Some("某部剧"), Some("Show"), Some("某部剧")];
    assert_eq!(titles, expected.map(|title| title.map(str::to_owned)));
}

#[test]
fn diff_122_a_release_code_is_no_episode() {
    let files = ["ABC-001.mp4", "ABC-002.mp4"];
    for scraper in ["javdatabase", "an-uploaded-plugin"] {
        assert_eq!(episode_names(&files, scraper), [None, None]);
    }
}

#[test]
fn diff_122_a_library_may_be_named_after_its_series() {
    for (root, expected) in [
        ("/media/葬送的芙莉莲", Some("葬送的芙莉莲")),
        ("/media/Breaking Bad (2008)", Some("Breaking Bad (2008)")),
        ("/media", None),
        ("/media/anime1", None),
        ("/media/TV Shows", None),
        ("/media/tv_shows-2", None),
        ("/media/电影", None),
        ("/mnt/S01", None),
    ] {
        assert_eq!(library_title(root), expected, "{root}");
    }
}
