//! Folders that hold unrelated films instead of one work (DIFF-122).

use crate::anime::{extract_episode_number_loose, parse_anime_filename};
use crate::clean::clean_folder_name;
use crate::ids::{extract_imdb_id, extract_jav_code, extract_tmdb_token};
use crate::infer::is_season_folder;
use crate::py::{parse_int, path_name, path_stem};

/// Scrapers that search by title. In their libraries `IMG_1234` is no release code.
const TITLE_SCRAPERS: [&str; 5] = ["auto", "bangumi", "none", "tmdb_movie", "tmdb_tv"];
/// Looks for one collection per folder, so its folders always stay together.
const COLLECTION_SCRAPER: &str = "tmdb_collection";

/// Splits `Blade.Runner.2049.2017.2160p` into the title and the release year behind it.
///
/// `title` is the whole name when nothing precedes the year.
#[must_use]
pub fn title_and_year(stem: &str) -> Option<(&str, i64)> {
    let mut words = stem.rsplit(|c: char| !c.is_alphanumeric());
    let year = words.find(|word| is_release_year(word))?;
    let title = stem[..stem.rfind(year)?].trim_end_matches(|c: char| !c.is_alphanumeric());
    Some((
        if title.is_empty() { stem } else { title },
        parse_int(year)?,
    ))
}

pub(crate) fn is_release_year(word: &str) -> bool {
    word.len() == 4 && parse_int(word).is_some_and(|year| (1888..=2030).contains(&year))
}

/// Whether the names in a library may hold release codes.
pub(crate) fn uses_codes(scraper: &str) -> bool {
    !TITLE_SCRAPERS.contains(&scraper)
}

fn source_id(name: &str) -> Option<String> {
    extract_imdb_id(name).or_else(|| extract_tmdb_token(name, "").map(|token| token.id.to_string()))
}

/// What a file name says about its film.
struct Film {
    /// A source id or a release code.
    id: Option<String>,
    title: String,
    year: Option<i64>,
    is_episode: bool,
    /// The title contains a number that could count episodes.
    is_numbered: bool,
}

impl Film {
    fn of(file: &str, scraper: &str) -> Self {
        let stem = path_stem(file);
        let code = || {
            uses_codes(scraper)
                .then(|| extract_jav_code(stem))
                .flatten()
        };
        let named = title_and_year(stem);
        let title = named.map_or(stem, |(title, _)| title);
        Self {
            id: source_id(stem).or_else(code),
            title: clean_folder_name(title),
            year: named.map(|(_, year)| year),
            is_episode: !parse_anime_filename(path_name(file))
                .episode_label
                .is_empty(),
            is_numbered: extract_episode_number_loose(title).is_some(),
        }
    }

    /// Versions and parts of one film are the same film.
    fn is_same(&self, other: &Self) -> bool {
        if let (Some(own), Some(other)) = (&self.id, &other.id) {
            return own == other;
        }
        let years = self.year.zip(other.year);
        self.title == other.title && years.is_none_or(|(own, other)| own == other)
    }
}

/// Whether two files of a folder are versions or parts of the same film.
#[must_use]
pub fn is_same_film(file: &str, other: &str, scraper: &str) -> bool {
    Film::of(file, scraper).is_same(&Film::of(other, scraper))
}

/// Whether every video of a folder is a film of its own, to be named, scraped and given a
/// cover separately.
///
/// `folder_levels` is the path below the library, `files` are the names of the videos
/// directly in it without extras, and `scraper` is the one in effect for the library. The
/// root of a library is always loose. Any other folder is when it holds at least two
/// different films and each name states its own year, source id or release code; whenever
/// that is in doubt the folder stays together.
#[must_use]
pub fn is_loose_folder<S: AsRef<str>>(folder_levels: &str, files: &[S], scraper: &str) -> bool {
    if matches!(folder_levels, "" | ".") {
        return true;
    }
    let mut levels = folder_levels.rsplit('/');
    let (name, parent) = (levels.next().unwrap_or(""), levels.next().unwrap_or(""));
    if scraper == COLLECTION_SCRAPER
        || is_season_folder(name)
        || source_id(name).or_else(|| source_id(parent)).is_some()
    {
        return false;
    }
    let mut films = Vec::with_capacity(files.len());
    for file in files {
        let film = Film::of(file.as_ref(), scraper);
        if film.is_episode || (film.id.is_none() && film.year.is_none()) {
            return false;
        }
        films.push(film);
    }
    let Some((first, rest)) = films.split_first() else {
        return false;
    };
    if rest.iter().all(|film| film.is_same(first)) {
        return false;
    }
    // `Blade Runner Final Cut (1982)` in `Blade Runner` is an edition of the same film, and
    // `01 Pilot (2020)`, `02 Return (2020)` may be episodes. Films from different years are
    // neither.
    let title = clean_folder_name(title_and_year(name).map_or(name, |(title, _)| title));
    let is_edition = |film: &Film| !title.is_empty() && film.title.starts_with(&title);
    let is_same_year = films
        .iter()
        .all(|film| film.id.is_none() && film.year == first.year);
    !(is_same_year && (films.iter().all(is_edition) || films.iter().all(|film| film.is_numbered)))
}
