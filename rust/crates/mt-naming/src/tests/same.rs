//! DIFF-111: which files are certain to be versions of the same film or episode.

use crate::is_same_work;

fn is_same(one: &str, other: &str, scraper: &str) -> bool {
    let split = |path: &'static str| path.rsplit_once('/').unwrap_or(("", path));
    let (one, other) = (one.to_owned().leak(), other.to_owned().leak());
    let is_same = is_same_work(split(one), split(other), scraper);
    assert_eq!(is_same, is_same_work(split(other), split(one), scraper));
    is_same
}

#[test]
fn diff_111_versions_of_the_same_work_are_recognised() {
    for (one, other) in [
        ("Alien.mkv", "Alien.1979.2160p.UHD.BluRay.x265-GROUP.mkv"),
        (
            "电影/异形 (1979)/异形 (1979).mkv",
            "下载/异形.1979.1080p.mkv",
        ),
        ("Alien.mkv", "Downloads/Alien.2160p.BluRay.x265-GROUP.mkv"),
        ("Alien (1979)/movie.mkv", "Alien (1979)/movie [2160p].mkv"),
        ("Alien {tmdb-348}.mkv", "异形 {tmdb-348}.mkv"),
        ("异形 {tmdb-348}/异形.mkv", "Downloads/异形.2160p.mkv"),
        (
            "怪奇物语 {tmdb-66732}/S01E01.mkv",
            "Stranger Things [tmdbid=66732]/S01E01.mkv",
        ),
        ("Alien.CD1.mkv", "Alien CD1 1080p.mkv"),
        ("1917 (2019).mkv", "下载/1917.2019.2160p.mkv"),
        ("ABP-123.mkv", "下载/ABP-123.mkv"),
        // Episodes. A folder counts where the name of the file says nothing.
        (
            "Lost/Lost - S01E01.mkv",
            "下载/Lost.S01E01.1080p.WEB-DL.mkv",
        ),
        ("Lost/Season 1/Lost - S01E01.mkv", "Lost/S01E01 Pilot.mkv"),
        ("Lost/Season 2/01.mkv", "Lost/Season 2/01 [1080p].mkv"),
        ("[G] Lost [01][720p].mkv", "下载/[H] Lost [01][1080p].mkv"),
        ("Lost/E01.mkv", "Lost/E01.1080p.mkv"),
        ("某剧/第01集.mkv", "下载/某剧 第1集.mkv"),
        ("S01E01.mkv", "S01E01.1080p.mkv"),
        ("正在看/01.mkv", "正在看/01.1080p.mkv"),
        ("Lost 01.mkv", "下载/Lost 01 [1080p].mkv"),
    ] {
        assert!(is_same(one, other, "auto"), "{one} | {other}");
    }
}

#[test]
fn diff_111_whatever_is_in_doubt_is_another_work() {
    for (one, other) in [
        ("Alien.mkv", "Bambi.mkv"),
        ("Alien.mkv", "Alien 2.mkv"),
        ("Dune (1984).mkv", "Dune (2021).mkv"),
        ("Alien {tmdb-348}.mkv", "Alien {tmdb-349}.mkv"),
        ("合集 {tmdb-1241}/魔法石.mkv", "合集 {tmdb-1241}/密室.mkv"),
        ("Alien.CD1.mkv", "Alien.CD2.mkv"),
        ("Alien.CD1.mkv", "Alien.mkv"),
        ("ABP-123.mkv", "ABP-124.mkv"),
        ("IMG_1234.mp4", "IMG_1235.mp4"),
        ("VID_20230501_120000.mp4", "VID_20230502_120000.mp4"),
        ("某综艺 20230501.mkv", "某综艺 20230508.mkv"),
        ("Talk.2023.05.01.1080p.mkv", "Talk.2023.05.02.1080p.mkv"),
        // Names that any film or series may have.
        ("Show/S01E01.mkv", "下载/Show/S01E01.mkv"),
        ("Alien (1979)/movie.mkv", "Bambi (1942)/movie.mkv"),
        ("Alien/上集.mkv", "Alien/下集.mkv"),
        ("Alien/上集.mkv", "Bambi/上集.mkv"),
        (
            "Alien/BDMV/STREAM/00001.m2ts",
            "Bambi/BDMV/STREAM/00001.m2ts",
        ),
        ("电影/video.mkv", "下载/video.mkv"),
        ("Show A/NCOP01.mkv", "Show B/NCOP01.mkv"),
        // Episodes.
        ("Show A/S01E01.mkv", "Show B/S01E01.mkv"),
        ("Show A/S01E01 Pilot.mkv", "Show B/S01E01 Pilot.mkv"),
        ("Show A/01 开始.mkv", "Show B/01 开始.mkv"),
        ("Lost/01.mkv", "Lost/02.mkv"),
        ("Lost/Season 1/01.mkv", "Lost/Season 2/01.mkv"),
        ("Season 1/01.mkv", "A/Season 1/01.mkv"),
        ("Lost/S01E01.mkv", "Lost/S02E01.mkv"),
        ("Lost/S01E01.mkv", "Lost/S01E02.mkv"),
        ("Lost (2005)/S01E01.mkv", "Lost (2019)/S01E01.mkv"),
        ("[G] Lost - 12 [1080p].mkv", "[G] Lost - 12.5 [1080p].mkv"),
        ("正在看/01.mkv", "孤独摇滚/01.mkv"),
        ("Lost 01.mkv", "Lost 02.mkv"),
        ("综艺/1001.mkv", "综艺/1002.mkv"),
    ] {
        assert!(!is_same(one, other, "auto"), "{one} | {other}");
    }
    assert!(!is_same("ABP-123.mkv", "ABP-124.mkv", "javdatabase"));
    assert!(is_same(
        "ABP-123.mkv",
        "下载/ABP-123 [1080p].mkv",
        "javdatabase"
    ));
}
