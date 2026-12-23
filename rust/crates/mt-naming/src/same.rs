//! Whether two files are certain to be versions of the same film or episode (DIFF-111).

use crate::anime::{
    bracket_body, is_technical_tag, marked_episode_at, parse_anime_filename, parse_episode_token,
    strip_language_suffix, strip_release_group,
};
use crate::clean::DISC_HINT;
use crate::dashed::dashed_episode;
use crate::ids::{extract_imdb_id, extract_jav_code, first_tmdb_token};
use crate::infer::{is_season_folder, season_from_folder};
use crate::loose::{is_release_year, uses_codes};
use crate::py::path_stem;
use crate::py_regex;
use crate::series::{episode_names, is_generic_folder, without_season};

py_regex! {
    ANY_BRACKET = r"\[[^\]]*\]|【[^】]*】|\([^)]*\)|（[^）]*）|\{[^}]*\}";
    /// The second number of `S01E01-02`.
    LAST_EPISODE = r"\d[\s._-]+(\d{1,4})[\s._-]*\z";
    /// A corrected release: `S01E01v2`.
    CORRECTED = r"(?i)\bS\d{1,3}E\d{1,4}v\d\b";
}

/// What files of any film may be called, without digits and separators.
const GENERIC_FILES: [&str; 43] = [
    "main", "feature", "title", "titlet", "untitled", "new", "temp", "tmp", "copy", "disc", "disk",
    "cd", "dvd", "bdmv", "stream", "videots", "vts", "part", "vol", "sp", "ova", "oad", "ncop",
    "nced", "op", "ed", "pv", "cm", "menu", "trailer", "sample", "上", "中", "下", "上集", "中集",
    "下集", "上部", "下部", "正片", "特典", "预告", "花絮",
];

/// The words of a name in lower case. Technical tags and ids are none.
#[derive(Default)]
struct Words {
    /// Up to the tags. What follows them comes from the release.
    outside: Vec<String>,
    /// Those in brackets, wherever they are.
    inside: Vec<String>,
    year: Option<String>,
}

impl Words {
    fn of(name: &str) -> Self {
        let mut words = Self::default();
        for span in ANY_BRACKET.find_all(name) {
            let bracket = &name[span];
            let body = bracket_body(bracket);
            let is_id = first_tmdb_token(&[bracket]).is_some() || extract_imdb_id(body).is_some();
            if !(is_id || is_technical_tag(body) || is_checksum(body)) {
                let said = split(body).filter(|word| !is_technical_tag(word));
                words.inside.extend(said.map(str::to_lowercase));
            }
        }
        let outside = ANY_BRACKET.sub(name, " ");
        // `4K Alien 1080p`
        let titled = split(&outside).skip_while(|word| is_technical_tag(word));
        let title = titled.take_while(|word| !is_technical_tag(word));
        words.outside = title.map(str::to_lowercase).collect();
        for said in [&mut words.inside, &mut words.outside] {
            let last = said.iter().rposition(|word| is_release_year(word));
            if let Some(last) = last.filter(|_| words.year.is_none()) {
                words.year = Some(said.remove(last));
            }
        }
        words
    }

    fn all(self) -> Vec<String> {
        [self.outside, self.inside].concat()
    }
}

fn split(name: &str) -> impl Iterator<Item = &str> {
    let words = name.split(|c: char| !c.is_alphanumeric());
    words.filter(|word| !word.is_empty())
}

/// `[5A1B2C3D]`, unlike the date `[20230501]`.
fn is_checksum(tag: &str) -> bool {
    tag.len() == 8
        && tag.chars().all(|c| c.is_ascii_hexdigit())
        && !tag.chars().all(|c| c.is_ascii_digit())
}

/// Whether the words could belong to any film or series.
fn is_generic(words: &[String], year: Option<&String>) -> bool {
    let letters = words.iter().flat_map(|word| word.chars());
    let letters: String = letters.filter(|c| c.is_alphabetic()).collect();
    match letters.as_str() {
        // `1917 (2019)`
        "" => year.is_none() || words.first().is_none_or(|number| number.len() != 4),
        letters => is_generic_folder(letters) || GENERIC_FILES.contains(&letters),
    }
}

/// The title that a name consists of, or its words if it has none.
fn film(words: Vec<String>, year: Option<&String>) -> (Option<Vec<String>>, Vec<String>) {
    if is_generic(&words, year) {
        (None, words)
    } else {
        (Some(words), Vec::new())
    }
}

/// `B` and `下集` are parts of something.
fn is_part(word: &str) -> bool {
    let mut letters = word.chars();
    let first = letters.next();
    match letters.count() {
        0 => first.is_some_and(|c| c.is_ascii_alphabetic() || "上中下前后後".contains(c)),
        1 => first.is_some_and(|c| "上中下前后後".contains(c)),
        _ => false,
    }
}

/// What a path says about its video.
struct Work<'a> {
    folder: &'a str,
    /// The film or series, from the folder if the file does not say.
    title: Option<Vec<String>>,
    year: Option<String>,
    /// The name of a file that says neither the title nor the episode, and what the name of
    /// an episode has in brackets.
    rest: Vec<String>,
    /// What follows the number of the episode.
    behind: Vec<String>,
    part: Option<String>,
    season: i64,
    /// `EP05`, or empty.
    episode: String,
    code: Option<String>,
    tmdb: Option<i64>,
    imdb: Option<String>,
    /// The ids are not only those of a folder, which may hold a whole collection of films.
    has_own_id: bool,
}

impl<'a> Work<'a> {
    fn of((folder, file): (&'a str, &str), scraper: &str) -> Self {
        let mut levels = folder.rsplit('/');
        let (name, parent) = (levels.next().unwrap_or(""), levels.next().unwrap_or(""));
        let file = CORRECTED.sub_with(file, |span| file[span.start..span.end - 2].to_owned());
        let file = file.as_str();
        let stem = path_stem(file);
        let info = parse_anime_filename(file);
        let named = episode_names(&[file], scraper).pop().flatten();
        let season = named.as_ref().and_then(|episode| episode.season);
        let season = season.or(info.season).or_else(|| season_from_folder(name));

        let mut words = Words::of(stem);
        let part = DISC_HINT.find(stem);
        let part = part.map(|span| split(&stem[span]).collect::<String>().to_lowercase());
        let part = part.or_else(|| words.outside.last().filter(|word| is_part(word)).cloned());
        let year = words.year.clone();
        let year = year.or_else(|| folder.rsplit('/').find_map(|level| Words::of(level).year));
        let (own, rest) = if info.episode_label.is_empty() {
            film(words.all(), year.as_ref())
        } else {
            let title = named.map_or(info.clean_title, |episode| episode.title);
            let title = film(Words::of(&title).all(), None).0;
            // Another group may have released the same episode.
            if title.is_some() && info.episode.is_some() {
                words.inside = Words::of(strip_release_group(stem)).inside;
            }
            let is_number =
                |word: &String| info.episode.is_some() && parse_episode_token(word) == info.episode;
            let rest = words.inside.into_iter().filter(|word| !is_number(word));
            (title, rest.collect())
        };
        let show = Words::of(if is_season_folder(name) { parent } else { name });
        let show_year = show.year.clone();
        let names = [stem, name, parent];
        let code = uses_codes(scraper).then(|| extract_jav_code(stem));
        Self {
            folder,
            has_own_id: own.is_none()
                || first_tmdb_token(&[stem]).is_some()
                || extract_imdb_id(stem).is_some(),
            title: own.or_else(|| film(show.all(), show_year.as_ref()).0),
            year,
            rest,
            behind: behind_episode(stem),
            part,
            season: season.unwrap_or(1),
            episode: info.episode_label,
            code: code.flatten(),
            tmdb: first_tmdb_token(&names).map(|token| token.id),
            imdb: names.iter().find_map(|name| extract_imdb_id(name)),
        }
    }
}

/// `Pilot` of `Lost S01E01 Pilot`, and `02` of `Lost S01E01-02`.
fn behind_episode(stem: &str) -> Vec<String> {
    let stem = strip_language_suffix(stem);
    let dashed =
        dashed_episode(&stem).map(|episode| (stem.as_str(), episode.title.end..episode.end));
    let marked = || {
        let text = strip_release_group(&stem);
        Some((text, marked_episode_at(text)?.0))
    };
    let Some((text, number)) = dashed.or_else(marked) else {
        return Vec::new();
    };
    let last = LAST_EPISODE.first_group(&text[number.clone()]);
    let behind = Words::of(&text[number.end..]).outside;
    last.map(str::to_owned).into_iter().chain(behind).collect()
}

/// Whether both files, each given as its folder below the library and its name, are certain
/// to be the same film or the same episode. Whatever the names leave open makes it uncertain.
#[must_use]
pub fn is_same_work(one: (&str, &str), other: (&str, &str), scraper: &str) -> bool {
    let (one, other) = (Work::of(one, scraper), Work::of(other, scraper));
    let is_same_id = (one.has_own_id || other.has_own_id)
        && (one.tmdb.is_some() && one.tmdb == other.tmdb
            || one.imdb.is_some() && one.imdb == other.imdb);
    let is_same_code = one.code.is_some() && one.code == other.code;
    let is_same_title = one.title == other.title && one.year == other.year;
    let is_same_place = one.folder == other.folder
        || is_same_code
        || one
            .title
            .as_ref()
            .is_some_and(|title| is_confirmed(title, [one.folder, other.folder]));
    (is_same_id || is_same_title && is_same_place)
        && (one.season, one.episode) == (other.season, other.episode)
        && one.part == other.part
        && one.rest == other.rest
        && is_same_episode_title(&one.behind, &other.behind)
        && agree(one.code, other.code)
        && agree(one.tmdb, other.tmdb)
        && agree(one.imdb, other.imdb)
}

/// Whether one of the folders is called like the film or series, and none nearly so, as
/// `Rocky 2` is.
fn is_confirmed(title: &[String], folders: [&str; 2]) -> bool {
    let title = title.join(" ");
    let levels = folders.iter().flat_map(|folder| folder.split('/'));
    let mut is_confirmed = false;
    for level in levels.map(|level| Words::of(level).all().join(" ")) {
        if level == title || without_season(&level) == title {
            is_confirmed = true;
        } else if level.contains(&title) {
            return false;
        }
    }
    is_confirmed
}

/// Only one of the files may say it, unless that could be a part of the episode.
fn is_same_episode_title(one: &[String], other: &[String]) -> bool {
    let has_part = |title: &[String]| {
        let is_numbered = |word: &String| word.chars().any(char::is_numeric);
        title.iter().any(|word| is_part(word) || is_numbered(word))
    };
    one == other || one.is_empty() && !has_part(other) || other.is_empty() && !has_part(one)
}

/// Whether two names do not contradict each other.
fn agree<T: PartialEq>(one: Option<T>, other: Option<T>) -> bool {
    one.zip(other).is_none_or(|(one, other)| one == other)
}
