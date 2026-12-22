//! One test per approved difference, and per Python oddity that is kept on purpose.

use super::*;

fn code(name: &str) -> Option<String> {
    extract_code(name, true)
}

// DIFF-031
#[test]
fn encoder_and_resolution_names_are_no_codes() {
    for name in [
        "Show.x264.mkv",
        "Movie.2020.1080p.x265-GROUP",
        "Show H-264",
        "h265",
        "[HEVC-10bit][FLAC]",
        "[Ma10p_1080p][x265_flac]",
        "Movie BluRay-1080p",
        "Show.x264_10bit",
    ] {
        assert_eq!(code(name), None, "{name}");
    }
    for (name, expected) in [
        ("x264 ABP-123", "ABP-123"),
        ("ABP-123.1080p.x265", "ABP-123"),
        ("SSIS_001 [HEVC-10bit]", "SSIS-001"),
        ("SSNI-456p", "SSNI-456"),
        // Python reads `abc456` this way.
        ("abc456-10bit", "ABC4-56"),
        // Short series, and makers that are also the name of a tag.
        ("H-123", "H-123"),
        ("X-456", "X-456"),
        ("CR-123", "CR-123"),
        ("WEB-1080", "WEB-1080"),
        ("HEVC-001", "HEVC-001"),
        ("DTS-051", "DTS-051"),
    ] {
        assert_eq!(code(name).as_deref(), Some(expected), "{name}");
    }
    assert_eq!(ids::clean_jav_title("ABP-123@x264"), "ABP-123");
}

// DIFF-032
#[test]
fn audio_tags_with_channels_are_not_part_of_the_title() {
    for tag in [
        "DDP5.1",
        "TrueHD7.1",
        "DTS-HD.MA.5.1",
        "AAC2.0",
        "FLAC2.0",
        "DDP5.1.Atmos",
        "DTS-X",
    ] {
        assert!(is_technical_tag(tag), "{tag}");
        for name in [
            format!("[G] Show [01][{tag}].mkv"),
            format!("Show.S01E01.{tag}.mkv"),
            format!("Show E01 1080p {tag} x264.mkv"),
        ] {
            assert_eq!(parse_anime_filename(&name).display_title, "Show - EP01");
        }
    }
    for (name, title) in [
        ("Area 5.1.mkv", "Area 5 1"),
        ("Show [Area 5.1].mkv", "Show Area 5 1"),
        ("Studio 2.0 AAC.mkv", "Studio 2 0"),
        ("Atmos.mkv", "Atmos"),
        ("Opusculum 7.1.mkv", "Opusculum 7 1"),
        ("DDP 51.mkv", "51"),
    ] {
        assert_eq!(clean_anime_title(name), title, "{name}");
    }
    assert!(!is_technical_tag("5.1"));
}

// DIFF-033
#[test]
fn a_code_after_whitespace_does_not_hide_a_compact_one() {
    assert_eq!(
        extract_jav_code("hello ABP-123 (ABC456)").as_deref(),
        Some("ABC-456")
    );
    assert_eq!(extract_jav_code("hello ABP-123"), None);
}

// DIFF-034
#[test]
fn brackets_keep_their_partner() {
    for (name, cleaned) in [
        ("Inception [tmdbid=27205][1080p]", "Inception [1080p]"),
        ("Show (2019)", "Show (2019)"),
        ("[葬送的芙莉莲][01]", "葬送的芙莉莲 [01]"),
        ("Show [tmdbid=1 (x)] y", "Show y"),
        ("Show (a [b) c", "Show (a b) c"),
        ("Show (2019", "Show 2019"),
        ("(2019) Up", "(2019) Up"),
        // Unchanged: no brackets, or nothing but a title in them.
        ("Show - 01", "Show - 01"),
        ("(葬送的芙莉莲)", "葬送的芙莉莲"),
    ] {
        assert_eq!(remove_tmdb_id_token(name), cleaned, "{name}");
    }
    assert_eq!(
        clean_folder_name("Inception [tmdbid=27205][1080p]"),
        "inception"
    );
    assert_eq!(clean_folder_name("(2019) Up"), "up");
    assert_eq!(generate_folder_identifier("Show (2019)"), "Show");
}

// DIFF-035
#[test]
fn numbers_that_belong_to_a_title_are_kept() {
    for (name, cleaned) in [
        ("1917", "1917"),
        ("1917 (2019)", "1917"),
        ("1917.2019.1080p", "1917"),
        ("2001.A.Space.Odyssey", "2001 a space odyssey"),
        ("2001太空漫游 (1968)", "2001太空漫游"),
        ("Blade.Runner.2049", "blade runner 2049"),
        ("银翼杀手2049 (2017)", "银翼杀手2049"),
        ("Blade Runner 2049 [tmdbid=335984]", "blade runner 2049"),
        ("1900 (1976)", "1900"),
        // Release years, ranges and other digit runs still go.
        ("The Matrix (1999)", "the matrix"),
        ("The.Matrix.1999.1080p", "the matrix p"),
        ("[2019] Up", "up"),
        ("Show 2001-2011", "show"),
        ("Movie 1234", "movie"),
    ] {
        assert_eq!(clean_folder_name(name), cleaned, "{name}");
    }
}

#[test]
fn numeric_titles_match_and_can_be_searched() {
    for (scraped, folder) in [
        ("1917", "1917 (2019)"),
        ("1917", "1917.2019.1080p"),
        ("2001: A Space Odyssey", "2001.A.Space.Odyssey.1968"),
        ("2001太空漫游", "2001太空漫游 (1968)"),
        ("Blade Runner 2049", "Blade.Runner.2049.2017"),
        // A folder that starts with its release year still matches.
        ("Inception", "2010 Inception"),
    ] {
        assert!(title_matches(scraped, folder, None), "{scraped} / {folder}");
    }
    assert!(!title_matches("1917", "2001 (1968)", None));
    assert_eq!(build_search_queries(&["1917 (2019)"]), ["1917"]);
    assert_eq!(build_search_queries(&["2019"]), [""; 0]);
    assert_eq!(
        build_search_queries(&["Blade Runner 2049 (2017)"])[0],
        "Blade Runner 2049 2017"
    );
}

// DIFF-036
#[test]
fn numbered_brackets_go_together() {
    for (name, cleaned) in [
        ("[01][02]", ""),
        ("[1][2][3][4]", ""),
        ("[01][02] Show", "show"),
        // The other bracket may hold the title.
        ("[01][葬送的芙莉莲]", "葬送的芙莉莲"),
        ("Show 01 02", "show 01 02"),
    ] {
        assert_eq!(clean_folder_name(name), cleaned, "{name}");
    }
    let hint = |name| clean::EPISODE_HINT.sub(name, " ");
    assert_eq!(hint("Show [01][02]"), "Show  ");
    assert_eq!(hint("[01][葬送的芙莉莲]"), " [葬送的芙莉莲]");
    assert_eq!(hint("Show [01]"), "Show [01]");
}

// DIFF-037
#[test]
fn a_title_may_contain_tmdb() {
    for name in ["The tmdb Show", "Show tmdbm", "tmdb=abc", "tmdb"] {
        assert_eq!(remove_tmdb_id_token(name), name);
    }
    for name in [
        "Show tmdb-603",
        "Show [tmdbid=tv:1399]",
        "Show [tmdbid=]",
        "Show tmdb=",
    ] {
        assert_eq!(remove_tmdb_id_token(name), "Show", "{name}");
    }
}

// DIFF-038
#[test]
fn a_name_without_extension_keeps_its_episode() {
    for name in [
        "Show.S01E05",
        "Show.EP05",
        "Show.EP.05",
        "Show.第5话",
        "Show.[05]",
        "Show.Vol.5",
    ] {
        for name in [
            name.to_owned(),
            format!("{name}.mkv"),
            format!("{name}.zh.srt"),
        ] {
            assert_eq!(extract_episode_number(&name), Some(5), "{name}");
            assert_eq!(clean_anime_title(&name), "Show", "{name}");
        }
    }
    for (name, stem) in [
        ("Show.S01E05.mkv", "Show.S01E05"),
        ("Season 1/Show.S01E05", "Show.S01E05"),
        ("The.Matrix.1999", "The.Matrix"),
        ("Movie.mp4", "Movie"),
        ("Show", "Show"),
    ] {
        assert_eq!(strip_known_extension(name), stem, "{name}");
    }
}

// DIFF-039, as in Python: `$` also matches before one final line break.
#[test]
fn a_language_suffix_may_precede_a_line_break() {
    assert_eq!(strip_language_suffix("Show.zh\n"), "Show\n");
    assert_eq!(strip_language_suffix("Show.zh\r\n"), "Show.zh\r\n");
    assert_eq!(strip_language_suffix("Show.zh\n\n"), "Show.zh\n\n");
}

// DIFF-040, as in Python: the noise words are removed twice, around the punctuation.
#[test]
fn joined_noise_words_are_removed() {
    assert_eq!(
        query::strip_search_noise("Show.1080p.x265-GROUP"),
        "Show GROUP"
    );
    assert_eq!(query::strip_search_noise("Show_x265_FLAC"), "Show");
    assert_eq!(query::strip_search_noise("Show WEB-DL"), "Show");
}

// DIFF-041, as in Python for now.
#[test]
fn a_sequel_matches_the_first_title() {
    assert!(title_matches("Aliens", "Alien", None));
    assert!(!title_matches("Up", "Alien", None));
}

// DIFF-042
#[test]
fn a_cover_counts_only_when_its_file_exists() {
    let nfo = Some(r#"{"nfo":{"title":"Show"}}"#);
    let key = "0123456789abcdef";
    assert!(has_local_data(nfo, Some(key), |cover| cover == key));
    let long = format!("/media/{}/cover.jpg", "x".repeat(80));
    for cover in [key, "/media/cover.jpg", &long] {
        assert!(!has_local_data(nfo, Some(cover), |_| false), "{cover}");
        assert!(
            !has_local_data(Some("{}"), Some(cover), |_| true),
            "{cover}"
        );
    }
    assert!(!has_local_data(nfo, Some(""), |_| true));
}

// DIFF-043, as in Python.
#[test]
fn a_clean_name_has_no_keyword_query() {
    assert_eq!(query::keyword_query("葬送的芙莉莲"), None);
    assert_eq!(build_search_queries(&["葬送的芙莉莲"]), ["葬送的芙莉莲"]);
    assert_eq!(query::keyword_query("Show 1080p").as_deref(), Some("Show"));
}

// DIFF-044, as in Python.
#[test]
fn full_width_digits_are_digits() {
    assert_eq!(extract_episode_number("Show ＃０１.mkv"), Some(1));
    assert_eq!(anime::parse_episode_token("０１"), Some(1));
    assert_eq!(anime::parse_episode_token("①"), None);
}

/// Title, season, number and label.
fn parsed(name: &str) -> (String, Option<i64>, Option<u32>, String) {
    let info = parse_anime_filename(name);
    assert_eq!(extract_episode_number(name), info.episode, "{name}");
    assert_eq!(clean_anime_title(name), info.clean_title, "{name}");
    // Subtitles and the metadata module pass names without their extension.
    let stem = py::path_stem(name);
    assert_eq!(parse_anime_filename(stem), info, "{stem}");
    if !info.episode_label.is_empty() {
        assert_eq!(extract_episode_number_loose(stem), info.episode, "{stem}");
    }
    (
        info.clean_title,
        info.season,
        info.episode,
        info.episode_label,
    )
}

#[test]
fn diff_116_episodes_after_a_dash() {
    for (name, title, season, episode) in [
        (
            "[SubsPlease] Sousou no Frieren - 01 (1080p) [F02B9CEE].mkv",
            "Sousou no Frieren",
            None,
            1,
        ),
        (
            "[Erai-raws] Sousou no Frieren - 01 [1080p][Multiple Subtitle].mkv",
            "Sousou no Frieren",
            None,
            1,
        ),
        (
            "[LoliHouse] Sousou no Frieren - 01 [WebRip 1080p HEVC-10bit AAC SRTx2].mkv",
            "Sousou no Frieren",
            None,
            1,
        ),
        (
            "[ANi] 葬送的芙莉蓮 - 01 [1080P][Baha][WEB-DL][AAC AVC][CHT].mp4",
            "葬送的芙莉蓮",
            None,
            1,
        ),
        (
            "【喵萌奶茶】葬送的芙莉莲 - 05 [1080p].mkv",
            "葬送的芙莉莲",
            None,
            5,
        ),
        (
            "[Commie]_Show_-_05v2_[BD_720p_AAC]_[AB12CD34].mkv",
            "Show",
            None,
            5,
        ),
        (
            "[SubsPlease] One Piece - 1100 (1080p) [ABC12345].mkv",
            "One Piece",
            None,
            1100,
        ),
        ("One Piece - 1100 [1080p].mkv", "One Piece", None, 1100),
        ("[G] Sazae-san - 2700 [1080p].mkv", "Sazae-san", None, 2700),
        ("[SubsPlease] 86 - 01 (1080p) [AB123456].mkv", "86", None, 1),
        (
            "[Eclipse] CLANNAD - 01 (848x480 h264) [AB12CD34].mkv",
            "CLANNAD",
            None,
            1,
        ),
        ("Show (2019) - 05 [1080p].mkv", "Show", None, 5),
        ("Show - 05 1080p WEB-DL.mkv", "Show", None, 5),
        ("[G] Show - 05.mkv", "Show", None, 5),
        ("[G] Show - 12 END [1080p].mkv", "Show", None, 12),
        ("[G] Show - 01-02 [1080p].mkv", "Show", None, 1),
        ("[G] Show - 2 - 05 [1080p].mkv", "Show - 2", None, 5),
        ("[G] Show - 05 - 100 Percent [1080p].mkv", "Show", None, 5),
        ("[G] Show - 05 The Beginning [1080p].mkv", "Show", None, 5),
        // With the season.
        (
            "[SubsPlease] Mushoku Tensei S2 - 03 (1080p) [1234ABCD].mkv",
            "Mushoku Tensei",
            Some(2),
            3,
        ),
        ("[G] Show Season 3 - 04 [1080p].mkv", "Show", Some(3), 4),
        ("[G] Show 2nd Season - 04 [1080p].mkv", "Show", Some(2), 4),
        (
            "[G] 无职转生 第2季 - 04 [1080p].mkv",
            "无职转生",
            Some(2),
            4,
        ),
        (
            "[G] 无职转生 第二季 - 04 [1080p].mkv",
            "无职转生",
            Some(2),
            4,
        ),
    ] {
        let expected = (
            title.to_owned(),
            season,
            Some(episode),
            episode_label(Some(episode)),
        );
        assert_eq!(parsed(name), expected, "{name}");
        assert_eq!(code(name), None, "{name}");
    }
}

#[test]
fn diff_116_episodes_that_are_no_whole_number() {
    for (name, label) in [
        ("[SubsPlease] Show - 12.5 (1080p) [E1234567].mkv", "EP12.5"),
        ("[G] Show - 06.5v2 [1080p].mkv", "EP06.5"),
        ("[G] Show - 12.5.mkv", "EP12.5"),
        ("Show - 12.5 [1080p].mkv", "EP12.5"),
        ("[G] Show - 00 [1080p].mkv", "EP00"),
    ] {
        let expected = ("Show".to_owned(), None, None, label.to_owned());
        assert_eq!(parsed(name), expected, "{name}");
        assert_eq!(
            parse_anime_filename(name).display_title,
            format!("Show - {label}")
        );
    }
}

#[test]
fn diff_116_numbers_that_belong_to_the_title() {
    for (name, title) in [
        // Nothing tells that these are episodes.
        ("Blade Runner - 2049.mkv", "Blade Runner - 2049"),
        ("Apollo - 13 (1995).mkv", "Apollo - 13"),
        ("One Piece - 1100.mkv", "One Piece - 1100"),
        ("[1995] Apollo - 13.mkv", "Apollo - 13"),
        ("[tmdbid=568] Apollo - 13.mkv", "Apollo - 13"),
        // Years, with and without a release group.
        ("Blade Runner - 2049 [1080p].mkv", "Blade Runner - 2049"),
        ("[G] Blade Runner - 2049 [1080p].mkv", "Blade Runner - 2049"),
        (
            "Blade Runner - 2049 (2017) [1080p].mkv",
            "Blade Runner - 2049",
        ),
        ("Death Race - 3000 [1080p].mkv", "Death Race - 3000"),
        // A film, because its year follows.
        ("Apollo - 13 (1995) [1080p].mkv", "Apollo - 13"),
        ("[G] Apollo - 13 [1080p] (1995).mkv", "Apollo - 13"),
        // Sequels.
        ("Toy Story - 3 [1080p].mkv", "Toy Story - 3"),
        (
            "Star Wars - 04 - A New Hope [1080p].mkv",
            "Star Wars - 04 - A New Hope",
        ),
        ("[G] Evangelion - 1.11 [1080p].mkv", "Evangelion - 1 11"),
        // A resolution.
        ("[G] Show - 1080p.mkv", "Show"),
    ] {
        let expected = (title.to_owned(), None, None, String::new());
        assert_eq!(parsed(name), expected, "{name}");
    }
}

#[test]
fn diff_116_marked_and_bracketed_episodes_come_first() {
    for (name, title, episode) in [
        ("[G] Show - 2 [05][1080p].mkv", "Show - 2", 5),
        ("[G] Show S01E05 - 12 [1080p].mkv", "Show - 12", 5),
        ("[G] Show EP05 - 12 [1080p].mkv", "Show - 12", 5),
    ] {
        let info = parse_anime_filename(name);
        assert_eq!(
            (info.clean_title.as_str(), info.episode),
            (title, Some(episode)),
            "{name}"
        );
    }
}
