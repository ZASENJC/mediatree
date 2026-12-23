//! DIFF-122: which folders hold unrelated films.

use crate::{is_loose_folder, is_same_film, title_and_year};

#[test]
fn diff_122_unrelated_films_are_loose() {
    let cases: [(&str, &[&str]); 15] = [
        ("电影", &["沙丘 (2021).mkv", "千与千寻 (2001).mkv"]),
        (
            "电影",
            &[
                "沙丘.Dune.2021.2160p.WEB-DL.mkv",
                "Inception.2010.x264-GRP.mkv",
            ],
        ),
        ("沙丘", &["沙丘 (1984).mkv", "沙丘 (2021).mkv"]),
        (
            "电影/科幻",
            &["Blade.Runner.2049.2017.2160p.mkv", "1917.2019.mkv"],
        ),
        ("电影", &["A [tmdbid=603].mkv", "B {tmdb-604}.mkv"]),
        ("电影", &["沙丘 (2021).mkv", "Matrix tt0133093.mkv"]),
        // One of them in two versions or two parts.
        (
            "电影",
            &[
                "沙丘 (2021).mkv",
                "沙丘 (2021) 4K.mkv",
                "千与千寻 (2001).mkv",
            ],
        ),
        (
            "电影",
            &[
                "沙丘.2021.CD1.mkv",
                "沙丘.2021.CD2.mkv",
                "千与千寻 (2001).mkv",
            ],
        ),
        // Sequels.
        (
            "Harry Potter",
            &["Harry Potter 1 (2001).mkv", "Harry Potter 2 (2002).mkv"],
        ),
        ("漫威", &["01. Iron Man (2008).mkv", "02. Thor (2011).mkv"]),
        ("2010", &["Inception (2010).mkv", "Toy Story 3 (2010).mkv"]),
        ("[4K]", &["Inception (2010).mkv", "Black Swan (2010).mkv"]),
        // The root of a library, whatever is in it.
        (".", &["沙丘.mkv"]),
        ("", &["Show.S01E01.mkv", "Show.S01E02.mkv"]),
        (".", &[]),
    ];
    for (folder, files) in cases {
        assert!(
            is_loose_folder(folder, files, "auto"),
            "{folder}: {files:?}"
        );
    }
}

#[test]
fn diff_122_versions_and_parts_stay_together() {
    let cases: [(&str, &[&str]); 9] = [
        (
            "沙丘",
            &["沙丘 (2021) 1080p.mkv", "沙丘 (2021) 2160p HDR.mkv"],
        ),
        ("沙丘", &["沙丘.2021.CD1.mkv", "沙丘.2021.CD2.mkv"]),
        ("沙丘", &["沙丘.2021.part1.mkv", "沙丘.2021.part2.mkv"]),
        ("沙丘", &["沙丘 CD1 (2021).mkv", "沙丘 CD2 (2021).mkv"]),
        (
            "Dune",
            &["Dune Part 1 (2021).mkv", "Dune Part 2 (2021).mkv"],
        ),
        (
            "沙丘",
            &[
                "沙丘 [tmdbid=438631].mkv",
                "Dune (2021) [tmdbid=438631].mkv",
            ],
        ),
        ("沙丘", &["沙丘 (2021).mkv", "沙丘 [tmdbid=438631].mkv"]),
        (
            "Blade Runner (1982)",
            &[
                "Blade Runner Final Cut (1982).mkv",
                "Blade Runner Theatrical (1982).mkv",
            ],
        ),
        ("电影", &["沙丘 (2021).mkv"]),
    ];
    for (folder, files) in cases {
        assert!(
            !is_loose_folder(folder, files, "auto"),
            "{folder}: {files:?}"
        );
    }
}

#[test]
fn diff_122_episodes_with_their_own_titles_stay_together() {
    let cases: [(&str, &[&str]); 10] = [
        (
            "剧",
            &["剧 S01E01 启程 (2020).mkv", "剧 S01E02 归来 (2020).mkv"],
        ),
        ("剧", &["剧.第1集.启程.2020.mkv", "剧.第2集.归来.2020.mkv"]),
        ("剧", &["剧 EP01 启程 2020.mkv", "剧 EP02 归来 2021.mkv"]),
        (
            "剧",
            &["[组] 剧 - 01 [2020].mkv", "[组] 剧 - 02 [2020].mkv"],
        ),
        ("剧", &["1x01 Pilot (2020).mkv", "1x02 Return (2020).mkv"]),
        ("剧", &["01 启程 (2020).mkv", "02 归来 (2020).mkv"]),
        ("剧", &["剧 01 (2020).mkv", "剧 02 (2020).mkv"]),
        // One recognised episode is enough.
        ("剧", &["沙丘 (2021).mkv", "剧 第3集 (2020).mkv"]),
        ("剧/Season 1", &["甲 (2020).mkv", "乙 (2021).mkv"]),
        ("剧/第2季", &["甲 (2020).mkv", "乙 (2021).mkv"]),
    ];
    for (folder, files) in cases {
        assert!(
            !is_loose_folder(folder, files, "auto"),
            "{folder}: {files:?}"
        );
    }
}

#[test]
fn diff_122_a_folder_in_doubt_stays_together() {
    let films: &[&str] = &["甲 (2020).mkv", "乙 (2021).mkv"];
    let cases: [(&str, &[&str]); 6] = [
        ("电影", &["沙丘 (2021).mkv", "千与千寻.mkv"]),
        ("电影", &["沙丘.mkv", "千与千寻.mkv"]),
        ("旅行", &["IMG_1234.mp4", "IMG_1235.mp4"]),
        // The folder names its work.
        ("某片 [tmdbid=603]", films),
        ("某片 [tmdbid=603]/花絮盘", films),
        ("空", &[]),
    ];
    for (folder, files) in cases {
        assert!(
            !is_loose_folder(folder, files, "auto"),
            "{folder}: {files:?}"
        );
    }
    assert!(is_loose_folder("系列", films, "tmdb_movie"));
    assert!(!is_loose_folder("系列", films, "tmdb_collection"));
}

#[test]
fn diff_122_release_codes_count_where_the_scraper_uses_them() {
    let different: &[&str] = &["ABC-001.mp4", "ABC-002 4K.mp4"];
    let unmarked: &[&str] = &["ABC-001.mp4", "片.mp4"];
    let same: &[&str] = &["ABC-001-CD1.mp4", "ABC-001-CD2.mp4", "ABC-001 4K.mp4"];
    for scraper in ["javdatabase", "an-uploaded-plugin"] {
        assert!(is_loose_folder("合集", different, scraper));
        assert!(!is_loose_folder("合集", unmarked, scraper));
        assert!(!is_loose_folder("合集", same, scraper));
    }
    assert!(!is_loose_folder("合集", different, "auto"));
}

#[test]
fn diff_122_two_files_of_one_film() {
    for (file, other, same) in [
        ("沙丘 (2021).mkv", "沙丘.2021.2160p.mkv", true),
        ("沙丘 (2021).mkv", "沙丘 (1984).mkv", false),
        ("沙丘 [tmdbid=1].mkv", "沙丘 [tmdbid=2].mkv", false),
        ("沙丘 [tmdbid=1].mkv", "Dune [tmdbid=1].mkv", true),
    ] {
        assert_eq!(is_same_film(file, other, "auto"), same, "{file}, {other}");
    }
}

#[test]
fn diff_122_the_title_precedes_the_year() {
    for (stem, expected) in [
        ("沙丘 (2021)", Some(("沙丘", 2021))),
        ("沙丘（2021）", Some(("沙丘", 2021))),
        ("Inception.2010.1080p.x264-GRP", Some(("Inception", 2010))),
        (
            "Blade.Runner.2049.2017.2160p",
            Some(("Blade.Runner.2049", 2017)),
        ),
        (
            "2001.A.Space.Odyssey.1968",
            Some(("2001.A.Space.Odyssey", 1968)),
        ),
        ("(2010) Inception", Some(("(2010) Inception", 2010))),
        ("2012", Some(("2012", 2012))),
        ("Blade Runner 2049", None),
        ("片", None),
    ] {
        assert_eq!(title_and_year(stem), expected, "{stem}");
    }
}
