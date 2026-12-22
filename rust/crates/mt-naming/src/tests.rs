//! Golden tests against the frozen Python output in `fixtures/golden/naming`.

use std::fmt::Debug;
use std::path::PathBuf;

use serde_json::Value;

use crate::py::PyRegex;
use crate::*;

fn golden(file: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../fixtures/golden/naming")
        .join(file);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_str(&text).unwrap()
}

fn rows<'a>(file: &'a Value, key: &str) -> &'a [Value] {
    file[key].as_array().unwrap()
}

/// Collects mismatches so one run shows all of them.
#[derive(Default)]
struct Mismatches(Vec<String>);

impl Mismatches {
    fn check<T: PartialEq + Debug>(&mut self, what: &str, input: &Value, actual: T, expected: T) {
        if actual != expected {
            self.0.push(format!(
                "{what} of {input}: got {actual:?}, want {expected:?}"
            ));
        }
    }

    fn finish(self) {
        assert!(
            self.0.is_empty(),
            "{} mismatches:\n{}",
            self.0.len(),
            self.0.join("\n")
        );
    }

    /// The remaining differences must be exactly the approved ones.
    fn finish_with(self, approved: &[&str]) {
        assert_eq!(self.0, approved, "\n{}", self.0.join("\n"));
    }
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

fn optional(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn number(value: &Value) -> Option<u32> {
    value.as_u64().map(|n| u32::try_from(n).unwrap())
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| items.iter().map(text).collect())
        .unwrap_or_default()
}

#[test]
fn anime_file_names() {
    let file = golden("anime_naming.parse.json");
    let mut seen = Mismatches::default();
    for row in rows(&file, "results") {
        let (input, stages) = (&row["input"], &row["stages"]);
        let name = input.as_str().unwrap();
        let info = parse_anime_filename(name);
        seen.check(
            "clean_title",
            input,
            info.clean_title,
            text(&row["clean_title"]),
        );
        seen.check("episode", input, info.episode, number(&row["episode"]));
        seen.check(
            "label",
            input,
            info.episode_label,
            text(&row["episode_label"]),
        );
        seen.check(
            "display",
            input,
            info.display_title,
            text(&row["display_title"]),
        );
        let stem = strip_known_extension(name);
        seen.check(
            "stem",
            input,
            stem,
            stages["strip_known_extension"].as_str().unwrap(),
        );
        let bare = strip_language_suffix(stem);
        seen.check(
            "group",
            input,
            strip_release_group(&bare).to_owned(),
            text(&stages["strip_release_group"]),
        );
        seen.check(
            "language",
            input,
            bare,
            text(&stages["strip_language_suffix"]),
        );
        seen.check(
            "key",
            input,
            normalize_title_key(name),
            text(&stages["normalize_title_key"]),
        );
    }
    seen.finish();
}

#[test]
fn name_tokens() {
    let file = golden("anime_naming.tokens.json");
    let mut seen = Mismatches::default();
    for row in rows(&file, "episode_label") {
        let input = &row["input"];
        // Negative numbers cannot occur: episodes come from digit runs.
        if input.as_i64().is_none_or(|n| n >= 0) {
            seen.check(
                "label",
                input,
                episode_label(number(input)),
                text(&row["label"]),
            );
        }
    }
    for row in rows(&file, "episode_tokens") {
        let token = text(&row["input"]);
        let episode = anime::parse_episode_token(&token);
        seen.check(
            "token",
            &row["input"],
            episode,
            number(&row["parse_episode_token"]),
        );
    }
    for row in rows(&file, "language_tags") {
        let tag = text(&row["input"]);
        seen.check(
            "tag",
            &row["input"],
            Some(is_language_tag(&tag)),
            row["is_language_tag"].as_bool(),
        );
        seen.check(
            "suffix",
            &row["input"],
            strip_language_suffix(&tag),
            text(&row["strip_language_suffix"]),
        );
    }
    seen.finish();
}

#[test]
fn technical_and_year_tokens() {
    let file = golden("anime_naming.tokens.json");
    let mut seen = Mismatches::default();
    for row in rows(&file, "technical_tags") {
        let tag = text(&row["input"]);
        seen.check(
            "compact",
            &row["input"],
            anime::compact_tag(&tag),
            text(&row["compact_tag"]),
        );
        seen.check(
            "technical",
            &row["input"],
            Some(is_technical_tag(&tag)),
            row["is_technical_tag"].as_bool(),
        );
    }
    for row in rows(&file, "year_tokens") {
        let token = text(&row["input"]);
        seen.check(
            "year",
            &row["input"],
            Some(is_year_token(&token)),
            row["is_year_token"].as_bool(),
        );
    }
    seen.finish();
}

#[test]
fn constants() {
    let file = golden("naming.constants.json");
    let sorted = |items: &[&str]| {
        let mut items: Vec<_> = items.iter().map(|item| (*item).to_owned()).collect();
        items.sort();
        items
    };
    assert_eq!(
        sorted(&LANGUAGE_TAGS),
        strings(&file["anime_naming.LANGUAGE_TAGS"])
    );
    assert_eq!(
        sorted(&anime::TECHNICAL_TAGS),
        strings(&file["anime_naming._TECH_EXACT"])
    );
    assert_eq!(
        sorted(&query::RELEASE_GROUPS),
        strings(&file["title_match.RELEASE_GROUP_TOKENS"])
    );
    assert_eq!(
        sorted(&VIDEO_EXTS),
        strings(&file["title_match.VIDEO_EXTS"])
    );
}

#[test]
fn hint_patterns() {
    let patterns: [(&str, &PyRegex); 20] = [
        ("CODE_PATTERN", &ids::CODE),
        ("CODE_PATTERN_UNDERSCORE", &ids::CODE_UNDERSCORE),
        ("DISC_HINT_PATTERN", &clean::DISC_HINT),
        ("EPISODE_HINT_PATTERN", &clean::EPISODE_HINT),
        ("GENERIC_SEARCH_QUERY_PATTERN", &query::GENERIC_QUERY),
        ("IMDB_ID_PATTERN", &ids::IMDB_ID),
        ("JAV_EXPLICIT_CODE_PATTERN", &ids::JAV_CODE),
        ("JAV_EXPLICIT_COMPACT_CODE_PATTERN", &ids::JAV_COMPACT_CODE),
        ("LANGUAGE_COMBO_PATTERN", &query::LANGUAGE_COMBO),
        ("LEADING_BRACKET_GROUP_PATTERN", &ids::LEADING_BRACKET_GROUP),
        ("MEDIA_NOISE_PATTERN", &query::MEDIA_NOISE),
        ("SEASON_HINT_PATTERN", &infer::SEASON_HINT),
        ("SEASON_PATTERN", &infer::SEASON_FOLDER),
        (
            "STANDALONE_EPISODE_NUMBER_PATTERN",
            &query::STANDALONE_EPISODE_NUMBER,
        ),
        ("TMDB_BRACKET_PATTERN", &ids::TMDB_BRACKET),
        ("TMDB_ID_PATTERN", &ids::TMDB_ID),
        ("TMDB_MALFORMED_PATTERN", &ids::TMDB_MALFORMED),
        ("TMDB_TYPED_PATTERN", &ids::TMDB_TYPED),
        (
            "TRAILING_RELEASE_GROUP_PATTERN",
            &query::TRAILING_RELEASE_GROUP,
        ),
        ("YEAR_HINT_PATTERN", &infer::YEAR_HINT),
    ];
    let file = golden("title_match.hint_patterns.json");
    let mut seen = Mismatches::default();
    for row in rows(&file, "results") {
        let input = &row["input"];
        let name = input.as_str().unwrap();
        for (label, pattern) in patterns {
            let expected = &row[label];
            let found = pattern.find(name).map(|span| {
                let start = name[..span.start].chars().count();
                (
                    start,
                    start + name[span.clone()].chars().count(),
                    name[span].to_owned(),
                )
            });
            let search = &expected["search"];
            let index = |at: usize| usize::try_from(search["span"][at].as_u64().unwrap()).unwrap();
            let wanted = (!search.is_null()).then(|| (index(0), index(1), text(&search["text"])));
            seen.check(label, input, found, wanted);
            seen.check(
                label,
                input,
                pattern.sub(name, " "),
                text(&expected["sub_space"]),
            );
        }
    }
    seen.finish();
}

#[test]
fn codes() {
    let file = golden("title_match.code.json");
    let mut seen = Mismatches::default();
    for row in rows(&file, "results") {
        let input = &row["input"];
        let name = input.as_str().unwrap();
        seen.check(
            "clean",
            input,
            ids::clean_jav_title(name),
            row["clean_jav_title"].as_str().unwrap(),
        );
        seen.check(
            "raw",
            input,
            ids::extract_code_raw(name),
            optional(&row["extract_code_raw"]),
        );
        seen.check(
            "code",
            input,
            extract_code(name, true),
            optional(&row["extract_code"]),
        );
        seen.check(
            "no_clean",
            input,
            extract_code(name, false),
            optional(&row["extract_code_no_clean"]),
        );
        seen.check(
            "explicit",
            input,
            ids::extract_explicit_jav_code(name),
            optional(&row["extract_explicit_jav_raw"]),
        );
        seen.check(
            "jav",
            input,
            extract_jav_code(name),
            optional(&row["extract_jav_code"]),
        );
    }
    seen.finish();
}

#[test]
fn tmdb_and_imdb_ids() {
    let file = golden("title_match.tmdb.json");
    let mut seen = Mismatches::default();
    for row in rows(&file, "results") {
        let input = &row["input"];
        let name = input.as_str().unwrap();
        seen.check(
            "imdb",
            input,
            extract_imdb_id(name),
            optional(&row["extract_imdb_id"]),
        );
        seen.check(
            "remove",
            input,
            remove_tmdb_id_token(name),
            text(&row["remove_tmdb_id_token"]),
        );
        let want = &row["token"];
        let wanted = want.as_object().map(|_| TmdbIdToken {
            id: want["id"].as_i64().unwrap(),
            media_type: match want["media_type"].as_str() {
                Some("movie") => Some(MediaType::Movie),
                Some("tv") => Some(MediaType::Tv),
                _ => None,
            },
            raw: text(&want["raw"]),
            source_name: text(&want["source_name"]),
            explicit: want["confidence"] == "explicit",
        });
        seen.check("token", input, extract_tmdb_token(name, ""), wanted);
    }
    seen.finish();
}

#[test]
fn a_code_after_whitespace_does_not_hide_a_compact_one() {
    assert_eq!(extract_jav_code("hello ABP-123"), None);
    assert_eq!(
        extract_jav_code("hello ABP-123 (ABC456)").as_deref(),
        Some("ABC-456")
    );
}

#[test]
fn cleaned_names() {
    let file = golden("title_match.cleaning.json");
    let mut seen = Mismatches::default();
    let mut numbered = Mismatches::default();
    for row in rows(&file, "results") {
        let input = &row["input"];
        let name = input.as_str().unwrap();
        seen.check(
            "alpha",
            input,
            extract_alpha(name),
            text(&row["extract_alpha"]),
        );
        seen.check("cjk", input, extract_cjk(name), text(&row["extract_cjk"]));
        seen.check(
            "romaji",
            input,
            extract_romaji(name),
            text(&row["extract_romaji"]),
        );
        seen.check(
            "identifier",
            input,
            generate_folder_identifier(name),
            text(&row["generate_folder_identifier"]),
        );
        seen.check(
            "remove",
            input,
            remove_tmdb_id_token(name),
            text(&row["remove_tmdb_id_token"]),
        );
        seen.check(
            "legacy",
            input,
            clean::clean_folder_name_without_numbers(name),
            text(&row["clean_folder_name"]),
        );
        numbered.check(
            "clean",
            input,
            clean_folder_name(name),
            text(&row["clean_folder_name"]),
        );
    }
    seen.finish();
    numbered.finish_with(&[
        r#"clean of "Blade.Runner.2049.2017.1080p.BluRay.x264.mkv": got "blade runner 2049 mkv", want "blade runner p mkv""#,
        r#"clean of "Blade.Runner.2049.2017.2160p.UHD.BluRay.x265.mkv": got "blade runner 2049 uhd mkv", want "blade runner p uhd mkv""#,
        r#"clean of "2001.A.Space.Odyssey.1968.1080p.mkv": got "2001 a space odyssey mkv", want "a space odyssey p mkv""#,
        r#"clean of "1917.2019.1080p.mkv": got "1917 mkv", want "p mkv""#,
        r#"clean of "Show.2099": got "show 2099", want "show""#,
    ]);
}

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

#[test]
fn matching_titles() {
    let file = golden("title_match.matching.json");
    let mut seen = Mismatches::default();
    for row in rows(&file, "results") {
        let input = &serde_json::json!([row["scraped"], row["folder"], row["code"]]);
        let (scraped, folder) = (text(&row["scraped"]), text(&row["folder"]));
        let matched = title_matches(&scraped, &folder, row["code"].as_str());
        seen.check(
            "match",
            input,
            Some(matched),
            row["title_matches"].as_bool(),
        );
        seen.check(
            "scraped",
            input,
            clean_folder_name(&scraped),
            text(&row["clean_scraped"]),
        );
        seen.check(
            "folder",
            input,
            clean_folder_name(&folder),
            text(&row["clean_folder"]),
        );
    }
    seen.finish_with(&[]);
}

#[test]
fn search_queries() {
    let file = golden("title_match.search.json");
    let mut seen = Mismatches::default();
    for row in rows(&file, "results") {
        let input = &row["raw_title"];
        let raw = text(input);
        let mut names = vec![raw.clone()];
        names.extend(strings(&row["fallback_names"]));
        names.extend(strings(&row["extra_aliases"]));
        seen.check(
            "noise",
            input,
            query::strip_search_noise(&raw),
            text(&row["_strip_search_noise"]),
        );
        seen.check(
            "keyword",
            input,
            query::keyword_query(&raw).into_iter().collect(),
            strings(&row["generate_keyword_queries"]),
        );
        seen.check(
            "specific",
            input,
            Some(is_specific_search_query(&raw)),
            row["is_specific_search_query"].as_bool(),
        );
        seen.check(
            "useful",
            input,
            Some(query::is_useful_search_query(&raw)),
            row["is_useful_search_query"].as_bool(),
        );
        seen.check(
            "queries",
            input,
            build_search_queries(&names),
            strings(&row["build_search_queries"]),
        );
        seen.check(
            "best",
            input,
            clean_search_title(&names),
            text(&row["clean_search_title"]),
        );
    }
    seen.finish_with(&[]);
}

#[test]
fn seasons() {
    let file = golden("title_match.season.json");
    let mut seen = Mismatches::default();
    for row in rows(&file, "results") {
        let (name, path) = (text(&row["folder_name"]), text(&row["folder_path"]));
        let data = &row["data"];
        let seasons: Option<Vec<i64>> = (data["tmdb_type"] == "tv").then(|| {
            let seasons = data["seasons"].as_array().unwrap();
            seasons
                .iter()
                .filter_map(|season| season["season_number"].as_i64())
                .collect()
        });
        let season = infer_season_number(
            &name,
            &path,
            seasons.as_deref(),
            row["existing_season"].as_i64(),
        );
        seen.check("season", row, season, row["infer_season_number"].as_i64());
        seen.check(
            "folder",
            row,
            Some(is_season_folder(&name)),
            row["is_season_folder"].as_bool(),
        );
    }
    seen.finish();
}

#[test]
fn neighbouring_videos_decide_the_media_type() {
    let infer = |path: &str, count, has_episode_pattern| {
        let hints = MediaTypeHints {
            path,
            siblings: DirVideos {
                count,
                has_episode_pattern,
            },
            ..MediaTypeHints::default()
        };
        let result = infer_tmdb_media_type(&hints, &["Up"]);
        (result.movie_score, result.tv_score, result.file_count)
    };
    // Checked against Python with real folders.
    assert_eq!(infer("/m/Up/Up.mkv", 1, false), (4, 0, 1));
    assert_eq!(infer("/m/Up/Up.mkv", 2, false), (2, 0, 2));
    assert_eq!(infer("/m/Up/Up.mkv", 2, true), (2, 4, 2));
    assert_eq!(infer("/m/Up/Up CD1.mkv", 2, false), (5, 0, 2));
    assert_eq!(infer("", 2, true), (2, 0, 0));
}

fn metadata_text(movie: &Value) -> Option<String> {
    match &movie["local_metadata"] {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        other => Some(other.to_string()),
    }
}

#[test]
fn media_types() {
    let file = golden("title_match.media_type.json");
    let mut seen = Mismatches::default();
    for row in rows(&file, "results") {
        let (movie, debug) = (&row["movie"], &row["debug"]);
        let metadata = metadata_text(movie).unwrap_or_default();
        let hints = MediaTypeHints {
            path: movie["path"].as_str().unwrap_or_default(),
            folder_levels: movie["folder_levels"].as_str().unwrap_or_default(),
            tmdb_type: movie["tmdb_type"].as_str(),
            has_tmdb_episode: movie["tmdb_season"].is_i64() || movie["tmdb_episode"].is_i64(),
            nfo_type: &nfo_type(&metadata),
            siblings: DirVideos::default(),
        };
        let result = infer_tmdb_media_type(&hints, &strings(&row["candidate_names"]));
        seen.check("reasons", movie, result.reasons, strings(&debug["reasons"]));
        seen.check(
            "movie",
            movie,
            Some(result.movie_score),
            number(&debug["movie_score"]),
        );
        seen.check(
            "tv",
            movie,
            Some(result.tv_score),
            number(&debug["tv_score"]),
        );
        seen.check(
            "inferred",
            movie,
            result.inferred.map(MediaType::as_str),
            row["inferred"].as_str(),
        );
    }
    let file = golden("title_match.dir_probe.json");
    for row in rows(&file, "results") {
        let videos = dir_videos(strings(&row["files"]).iter().map(String::as_str));
        seen.check(
            "count",
            row,
            u64::try_from(videos.count).ok(),
            row["file_count"].as_u64(),
        );
        seen.check(
            "episodes",
            row,
            Some(videos.has_episode_pattern),
            row["has_episode_pattern"].as_bool(),
        );
    }
    seen.finish();
}

#[test]
fn scraping_predicates() {
    let file = golden("title_match.predicates.json");
    let mut seen = Mismatches::default();
    for row in rows(&file, "results") {
        let movie = &row["movie"];
        let metadata = metadata_text(movie);
        let cover = movie["cover_local"].as_str();
        let meaningful = metadata
            .as_deref()
            .is_some_and(has_meaningful_local_metadata);
        seen.check(
            "meaningful",
            movie,
            Some(meaningful),
            row["_meaningful_local_metadata"].as_bool(),
        );
        // Python only tested the cover's length; the file must exist now.
        let local = has_local_data(metadata.as_deref(), cover, |cover| cover.len() < 80);
        seen.check("local", movie, Some(local), row["has_local_data"].as_bool());
        assert!(!has_local_data(metadata.as_deref(), cover, |_| false));
        let bangumi = movie["bangumi_id"].as_i64().map(|id| id.to_string());
        let columns = ScrapedColumns {
            title: movie["title"].as_str(),
            cover_local: cover,
            cover_remote: movie["cover_remote"].as_str(),
            tmdb_id: movie["tmdb_id"].as_i64(),
            source_id: movie["source_id"].as_str(),
            bangumi_id: bangumi.as_deref(),
            javdb_id: movie["javdb_id"].as_str(),
            javdb_url: movie["javdb_url"].as_str(),
        };
        seen.check(
            "complete",
            movie,
            Some(has_complete_scraped_data(&columns)),
            row["has_complete_scraped_data"].as_bool(),
        );
    }
    seen.finish();
}
