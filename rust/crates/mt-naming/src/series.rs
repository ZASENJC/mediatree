//! Episodes that lie directly in the root of a library, where no folder names their series
//! (DIFF-122).

use std::collections::BTreeMap;

use crate::anime::{
    clean_anime_title, marked_episode_at, normalize_title_key, strip_known_extension,
    strip_language_suffix, strip_release_group,
};
use crate::dashed::{dashed_episode, season_number};
use crate::ids::{extract_jav_code, remove_tmdb_id_token};
use crate::loose::{title_and_year, uses_codes};
use crate::py::{parse_int, path_name};
use crate::py_regex;
use crate::query::is_specific_search_query;

py_regex! {
    /// `S02` of `S02E05` and `2` of `2x05`.
    MARKED_SEASON = r"(?i)^(?:S(\d{1,3})|(\d{1,3})x)";
    /// The season before the number: `Show S2 - 05`, `某部剧第2季 第5集`.
    SEASON = concat!(
        r"(?i)(?:(?:^|[\s_.]+)(?:S(\d{1,2})|Season[\s_.]*(\d{1,2})",
        r"|(\d{1,2})(?:st|nd|rd|th)[\s_.]+Season)",
        r"|第\s*(\d{1,2}|[一二三四五六七八九十])\s*[季期])[\s_.\-–—\[(【（]*(?m:$)",
    );
    /// A bare number, as in `Show 01` and `01 Pilot`.
    COUNT = r"(?:^|[\s._\-\[(])(?P<number>\d{1,3})(?:v\d)?(?P<ahead>(?m:$)|[\s._\-\])])";
}

/// Fewer files that count without leading zeros are more likely sequels (`Rocky 2`).
const LONG_COUNT: usize = 4;

/// Folders that are named after what they hold in general, without digits and separators.
const GENERIC_FOLDERS: [&str; 56] = [
    "media",
    "medias",
    "medialibrary",
    "library",
    "video",
    "videos",
    "movie",
    "movies",
    "film",
    "films",
    "tv",
    "tvshow",
    "tvshows",
    "tvseries",
    "show",
    "shows",
    "series",
    "anime",
    "animes",
    "animation",
    "bangumi",
    "drama",
    "dramas",
    "documentary",
    "documentaries",
    "download",
    "downloads",
    "data",
    "nas",
    "disk",
    "share",
    "shared",
    "storage",
    "volume",
    "mnt",
    "plex",
    "媒体",
    "媒体库",
    "视频",
    "影视",
    "影视库",
    "电影",
    "电视",
    "电视剧",
    "剧集",
    "连续剧",
    "番剧",
    "新番",
    "动漫",
    "动画",
    "动画片",
    "综艺",
    "纪录片",
    "下载",
    "资源",
    "其他",
];

/// The folder of a library when it can be the title of the series in it.
#[must_use]
pub fn library_title(root: &str) -> Option<&str> {
    let name = path_name(root);
    let words: String = name.chars().filter(|c| c.is_alphabetic()).collect();
    (!is_generic_folder(&words) && is_specific_search_query(name)).then_some(name)
}

/// Whether the letters of a name say only what a folder holds in general.
pub(crate) fn is_generic_folder(letters: &str) -> bool {
    GENERIC_FOLDERS.contains(&letters.to_lowercase().as_str())
}

/// `Lost` of `Lost Season 1`.
pub(crate) fn without_season(name: &str) -> &str {
    let title = SEASON.find(name).map(|season| &name[..season.start]);
    title.map_or(name, str::trim_end)
}

/// An episode as its file name states it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpisodeName {
    /// The title of the series: what precedes the number, so never the title of the episode.
    /// Empty in `S01E02 Pilot`.
    pub title: String,
    /// `None` when the name does not state one.
    pub season: Option<i64>,
    pub episode: u32,
}

impl EpisodeName {
    /// `before` is what precedes the number.
    fn new(before: &str, season: Option<i64>, episode: u32) -> Self {
        let written = SEASON.find(before);
        let title = written
            .as_ref()
            .map_or(before, |span| &before[..span.start]);
        let written = written.and_then(|span| season_number(SEASON.first_group(&before[span])?));
        Self {
            title: clean_anime_title(&remove_tmdb_id_token(title)),
            season: season.or(written),
            episode,
        }
    }
}

/// Reads the episodes among the videos in the root of a library; the others are `None`.
///
/// `Show 01`, `Show 02` or `01`, `02` carry no marker. They count as episodes only together:
/// the same title, numbers that differ, no different years, and either a leading zero or a
/// long count. `scraper` is the one in effect for the library, as in
/// [`is_loose_folder`](crate::is_loose_folder); a file with a release code is no episode.
#[must_use]
pub fn episode_names<S: AsRef<str>>(files: &[S], scraper: &str) -> Vec<Option<EpisodeName>> {
    let stem = |file: &S| strip_language_suffix(strip_known_extension(path_name(file.as_ref())));
    let stems: Vec<_> = files.iter().map(stem).collect();
    let has_code = |stem: &str| uses_codes(scraper) && extract_jav_code(stem).is_some();
    let names = stems
        .iter()
        .map(|stem| marked(stem).filter(|_| !has_code(stem)));
    let mut names: Vec<_> = names.collect();
    let mut counts: BTreeMap<String, Vec<(usize, EpisodeName, bool)>> = BTreeMap::new();
    for (index, stem) in stems.iter().enumerate() {
        if names[index].is_none() && !has_code(stem) {
            if let Some((name, is_padded)) = counted(stem) {
                let key = normalize_title_key(&name.title);
                counts
                    .entry(key)
                    .or_default()
                    .push((index, name, is_padded));
            }
        }
    }
    for files in counts.into_values() {
        if is_count(&files, |index| {
            title_and_year(&stems[index]).map(|(_, year)| year)
        }) {
            for (index, name, _) in files {
                names[index] = Some(name);
            }
        }
    }
    names
}

fn marked(stem: &str) -> Option<EpisodeName> {
    if let Some(dashed) = dashed_episode(stem) {
        let title = &stem[dashed.title];
        return Some(EpisodeName::new(title, dashed.season, dashed.number?));
    }
    let text = strip_release_group(stem);
    let (span, episode) = marked_episode_at(text)?;
    // A volume may be a film: `Kill Bill Vol. 1`.
    if text[span.clone()].to_lowercase().starts_with("vol") {
        return None;
    }
    let season = MARKED_SEASON.first_group(&text[span.clone()]);
    Some(EpisodeName::new(
        &text[..span.start],
        season.and_then(parse_int),
        episode,
    ))
}

/// The first bare number, and whether it has a leading zero.
fn counted(stem: &str) -> Option<(EpisodeName, bool)> {
    let text = strip_release_group(stem);
    let (span, [number]) = COUNT.groups(text, ["number"])?;
    let episode = u32::try_from(parse_int(number)?).ok()?;
    let name = EpisodeName::new(&text[..span.start], None, episode);
    Some((name, number.starts_with('0')))
}

fn is_count(files: &[(usize, EpisodeName, bool)], year: impl Fn(usize) -> Option<i64>) -> bool {
    let mut numbers: Vec<_> = files.iter().map(|(_, name, _)| name.episode).collect();
    numbers.sort_unstable();
    let differ = numbers.windows(2).all(|pair| pair[0] != pair[1]);
    let is_padded = files.iter().any(|(_, _, is_padded)| *is_padded);
    let is_long = files.len() >= LONG_COUNT && numbers.last().is_some_and(|last| *last >= 10);
    let first = year(files[0].0);
    let one_year = files.iter().all(|(index, ..)| year(*index) == first);
    files.len() > 1 && differ && one_year && (is_padded || is_long)
}
