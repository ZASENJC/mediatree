//! Season and media-type inference (Python: `title_match.py`).

use serde_json::Value;

use crate::clean::{DISC_HINT, EPISODE_HINT};
use crate::ids::MediaType;
use crate::py::{lower_suffix, parse_int, path_stem, strip};
use crate::py_regex;

/// Extensions the scanner treats as media. Subtitle matching counts a wider set.
pub const VIDEO_EXTS: [&str; 11] = [
    ".mp4", ".mkv", ".avi", ".mov", ".wmv", ".flv", ".m4v", ".ts", ".webm", ".mpg", ".mpeg",
];

py_regex! {
    SEASON_HINT =
        r"(?i)(?:\bS(?:eason)?\s*\d{1,3}\b|\bSpecials?\b|第\s*\d{1,3}\s*[季期])";
    YEAR_HINT = r"[\(\[](?:19|20)\d{2}[\)\]]";
    SEASON_FOLDER =
        r"(?i)^(?:S(?:eason)?[-\s]*\d{1,3}|第\s*\d{1,3}\s*[季期]|Cour\s*\d{1,2}|Specials?)";
    NUMBER = r"\d+";
}

/// Whether a folder name starts like a season (`Season 1`, `第2季`, `Specials`).
#[must_use]
pub fn is_season_folder(name: &str) -> bool {
    SEASON_FOLDER.is_match(name)
}

/// The season a folder name states; specials are season 0.
#[must_use]
pub fn season_from_folder(name: &str) -> Option<i64> {
    if !is_season_folder(name) {
        return None;
    }
    if let Some(number) = NUMBER.find(name) {
        return parse_int(&name[number]);
    }
    matches!(strip(name).to_lowercase().as_str(), "specials" | "special").then_some(0)
}

/// Orders sibling season folders by the first number in their name; unnumbered ones go last.
#[must_use]
pub fn folder_season_sort_key(folder_name: &str) -> i64 {
    NUMBER
        .find(folder_name)
        .and_then(|number| parse_int(&folder_name[number]))
        .unwrap_or(9999)
}

/// The season a folder belongs to.
///
/// `tv_seasons` holds the season numbers of a TMDB series, or `None` when the match is not
/// one; `existing_season` is what the scan detected from the path.
#[must_use]
pub fn infer_season_number(
    folder_name: &str,
    folder_path: &str,
    tv_seasons: Option<&[i64]>,
    existing_season: Option<i64>,
) -> Option<i64> {
    let mut parents = folder_path
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .rev()
        .skip(1);
    if let Some(season) =
        season_from_folder(folder_name).or_else(|| parents.find_map(season_from_folder))
    {
        return Some(season);
    }
    let seasons = tv_seasons?;
    let mut numbered = seasons.iter().copied().filter(|season| *season >= 0);
    if let (Some(only), None) = (numbered.next(), numbered.next()) {
        return Some(only);
    }
    existing_season
        .or_else(|| seasons.iter().copied().find(|season| *season > 0))
        .or(Some(1))
}

/// The videos in one directory, as media-type inference sees them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DirVideos {
    pub count: usize,
    pub has_episode_pattern: bool,
}

/// Summarizes the regular files of a directory.
#[must_use]
pub fn dir_videos<'a>(file_names: impl IntoIterator<Item = &'a str>) -> DirVideos {
    let stems: Vec<_> = file_names
        .into_iter()
        .filter(|name| VIDEO_EXTS.contains(&lower_suffix(name).as_str()))
        .map(path_stem)
        .collect();
    DirVideos {
        count: stems.len(),
        has_episode_pattern: EPISODE_HINT.is_match(&stems.join(" ")),
    }
}

/// What is already known about a file whose media type is wanted.
#[derive(Debug, Clone, Default)]
pub struct MediaTypeHints<'a> {
    pub path: &'a str,
    pub folder_levels: &'a str,
    pub tmdb_type: Option<&'a str>,
    /// Whether the row already has a TMDB season or episode.
    pub has_tmdb_episode: bool,
    /// From [`nfo_type`].
    pub nfo_type: &'a str,
    /// The videos next to `path`; ignored when `path` is empty.
    pub siblings: DirVideos,
}

/// Scores behind [`infer_tmdb_media_type`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MediaTypeInference {
    pub movie_score: u32,
    pub tv_score: u32,
    pub reasons: Vec<String>,
    pub file_count: usize,
    pub inferred: Option<MediaType>,
}

impl MediaTypeInference {
    fn add(&mut self, media: MediaType, score: u32, reason: &str) {
        match media {
            MediaType::Movie => self.movie_score += score,
            MediaType::Tv => self.tv_score += score,
        }
        self.reasons
            .push(format!("{reason}:+{score}{}", media.as_str()));
    }

    fn add_known_facts(&mut self, hints: &MediaTypeHints<'_>) {
        match hints.tmdb_type {
            Some("tv") => self.add(MediaType::Tv, 5, "existing_tmdb_type_tv"),
            Some("movie") => self.add(MediaType::Movie, 5, "existing_tmdb_type_movie"),
            _ => {}
        }
        if hints.has_tmdb_episode {
            self.add(MediaType::Tv, 5, "existing_tmdb_episode");
        }
        match hints.nfo_type {
            kind @ ("tvshow" | "episodedetails" | "episode") => {
                self.add(MediaType::Tv, 5, &format!("nfo_{kind}"));
            }
            "movie" => self.add(MediaType::Movie, 5, "nfo_movie"),
            _ => {}
        }
    }
}

/// Decides between movie and series; a lead of two points is required.
#[must_use]
pub fn infer_tmdb_media_type<S: AsRef<str>>(
    hints: &MediaTypeHints<'_>,
    candidate_names: &[S],
) -> MediaTypeInference {
    let mut parts = vec![hints.path, hints.folder_levels];
    let names = candidate_names.iter().map(AsRef::as_ref);
    parts.extend(names.filter(|name| !name.is_empty()));
    let haystack = parts.join(" / ");
    let has_episode = EPISODE_HINT.is_match(&haystack);
    let has_season = SEASON_HINT.is_match(&haystack);

    let mut result = MediaTypeInference::default();
    if has_episode {
        result.add(MediaType::Tv, 5, "episode_pattern");
    }
    if has_season {
        result.add(MediaType::Tv, 4, "season_pattern");
    }
    result.add_known_facts(hints);
    if !hints.path.is_empty() {
        let videos = hints.siblings;
        result.file_count = videos.count;
        if videos.count > 1 && videos.has_episode_pattern {
            result.add(MediaType::Tv, 4, "multi_episode_dir");
        } else if videos.count == 1 && !has_episode && !has_season {
            result.add(MediaType::Movie, 2, "single_video_no_episode");
        } else if videos.count > 1 && DISC_HINT.is_match(&haystack) {
            result.add(MediaType::Movie, 3, "disc_part_multi_file");
        }
    }
    if !has_episode && YEAR_HINT.is_match(&haystack) {
        result.add(MediaType::Movie, 2, "year_no_episode");
    }
    if !has_episode && !has_season {
        result.add(MediaType::Movie, 2, "no_season_episode_structure");
    }

    if result.tv_score >= result.movie_score + 2 {
        result.inferred = Some(MediaType::Tv);
    } else if result.movie_score >= result.tv_score + 2 {
        result.inferred = Some(MediaType::Movie);
    }
    result
}

fn json_object(raw: &str) -> Option<serde_json::Map<String, Value>> {
    match serde_json::from_str(raw) {
        Ok(Value::Object(fields)) => Some(fields),
        _ => None,
    }
}

/// The lower-cased NFO root element recorded in a `movies.local_metadata` value.
#[must_use]
pub fn nfo_type(local_metadata: &str) -> String {
    let Some(fields) = json_object(local_metadata) else {
        return String::new();
    };
    let nested = fields.get("nfo").and_then(|nfo| nfo.get("nfo_type"));
    let kind = [nested, fields.get("nfo_type")]
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .find(|kind| !kind.is_empty());
    kind.unwrap_or_default().to_lowercase()
}

/// Whether `movies.local_metadata` holds more than file-name parsing results.
#[must_use]
pub fn has_meaningful_local_metadata(local_metadata: &str) -> bool {
    let Some(fields) = json_object(local_metadata) else {
        return false;
    };
    let filled = |key: &str| {
        fields.get(key).is_some_and(|value| match value {
            Value::Null => false,
            Value::String(text) => !text.is_empty(),
            Value::Array(items) => !items.is_empty(),
            Value::Object(fields) => !fields.is_empty(),
            _ => true,
        })
    };
    (filled("nfo") && fields["nfo"].is_object())
        || ["title", "original_title", "plot", "year", "premiered"]
            .into_iter()
            .any(filled)
}

/// Whether local files alone describe a movie, so scraping can be skipped.
///
/// `cover_exists` must check the file itself.
#[must_use]
pub fn has_local_data(
    local_metadata: Option<&str>,
    cover_local: Option<&str>,
    cover_exists: impl FnOnce(&str) -> bool,
) -> bool {
    local_metadata.is_some_and(has_meaningful_local_metadata)
        && cover_local.is_some_and(|cover| !cover.is_empty() && cover_exists(cover))
}

/// The scraped columns that decide whether a movie needs scraping again.
#[derive(Debug, Clone, Default)]
pub struct ScrapedColumns<'a> {
    pub title: Option<&'a str>,
    pub cover_local: Option<&'a str>,
    pub cover_remote: Option<&'a str>,
    pub tmdb_id: Option<i64>,
    pub source_id: Option<&'a str>,
    pub bangumi_id: Option<&'a str>,
    pub javdb_id: Option<&'a str>,
    pub javdb_url: Option<&'a str>,
}

/// Whether a movie has a title, a cover and a source id.
#[must_use]
pub fn has_complete_scraped_data(row: &ScrapedColumns<'_>) -> bool {
    let filled = |value: Option<&str>| value.is_some_and(|text| !text.is_empty());
    row.title.is_some_and(|title| !strip(title).is_empty())
        && (filled(row.cover_local) || filled(row.cover_remote))
        && (row.tmdb_id.is_some_and(|id| id != 0)
            || [row.source_id, row.bangumi_id, row.javdb_id, row.javdb_url]
                .into_iter()
                .any(filled))
}
