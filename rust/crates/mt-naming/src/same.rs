//! Whether two files are certain to be versions of the same film or episode (DIFF-111).

use crate::anime::{is_technical_tag, normalize_title_key, parse_anime_filename};
use crate::clean::{clean_folder_name, DISC_HINT, SQUARE_BRACKETS};
use crate::ids::{extract_imdb_id, extract_jav_code, first_tmdb_token, remove_tmdb_id_token};
use crate::infer::{is_season_folder, season_from_folder};
use crate::loose::{title_and_year, uses_codes};
use crate::py::path_stem;
use crate::series::{episode_names, is_generic_folder};

/// What files of any film may be called, without digits and separators.
const GENERIC_FILES: [&str; 43] = [
    "main", "feature", "title", "titlet", "untitled", "new", "temp", "tmp", "copy", "disc", "disk",
    "cd", "dvd", "bdmv", "stream", "videots", "vts", "part", "vol", "sp", "ova", "oad", "ncop",
    "nced", "op", "ed", "pv", "cm", "menu", "trailer", "sample", "上", "中", "下", "上集", "中集",
    "下集", "上部", "下部", "正片", "特典", "预告", "花絮",
];

/// A title that tells a work from others.
struct Title {
    words: String,
    /// All but the year. Cleaning drops numbers of four digits, as those of `IMG_1234`.
    numbers: Vec<String>,
    year: Option<i64>,
}

impl Title {
    fn of(name: &str) -> Option<Self> {
        let name = SQUARE_BRACKETS.sub(&remove_tmdb_id_token(name), " ");
        let named = title_and_year(&name);
        let title = before_tags(named.map_or(&name, |(title, _)| title));
        let year = named.map(|(_, year)| year);
        let words = clean_folder_name(title);
        let numbers = before_tags(&name).split(|c: char| !c.is_ascii_digit());
        let numbers = numbers.map(|number| number.trim_start_matches('0'));
        let is_year = |number: &str| year.is_some_and(|year| number == year.to_string());
        let numbers = numbers.filter(|number| !number.is_empty() && !is_year(number));
        let numbers: Vec<_> = numbers.map(str::to_owned).collect();
        let letters: String = words.chars().filter(|c| c.is_alphabetic()).collect();
        let is_generic = match letters.as_str() {
            // `1917 (2019)`
            "" => year.is_none() || numbers.first().is_none_or(|number| number.len() != 4),
            letters => is_generic_folder(letters) || GENERIC_FILES.contains(&letters),
        };
        (!is_generic).then_some(Self {
            words,
            numbers,
            year,
        })
    }

    /// `01 Pilot` is an episode of anything.
    fn of_file(name: &str) -> Option<Self> {
        let title = Self::of(name)?;
        let is_counted = title.words.starts_with(|c: char| c.is_ascii_digit());
        (title.year.is_some() || !is_counted).then_some(title)
    }
}

/// `Alien` of `Alien.2160p.UHD`.
fn before_tags(name: &str) -> &str {
    let mut start = 0;
    for word in name.split(|c: char| !c.is_alphanumeric()) {
        if start > 0 && is_technical_tag(word) {
            return &name[..start];
        }
        start += word.len();
        start += name[start..].chars().next().map_or(0, char::len_utf8);
    }
    name
}

/// What a path says about its video.
struct Work<'a> {
    folder: &'a str,
    /// The film or series, from the folder if the file does not say.
    title: Option<Title>,
    /// The name of a file that says neither the title nor the episode.
    rest: Option<String>,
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
        let stem = path_stem(file);
        let info = parse_anime_filename(file);
        let named = episode_names(&[file], scraper).pop().flatten();
        let own = match &named {
            Some(episode) => Title::of_file(&episode.title),
            None if info.episode_label.is_empty() => Title::of_file(stem),
            None => Title::of_file(&info.clean_title),
        };
        let season = named.and_then(|episode| episode.season).or(info.season);
        let season = season.or_else(|| season_from_folder(name)).unwrap_or(1);
        let show = if is_season_folder(name) { parent } else { name };
        let names = [stem, name, parent];
        let has_own_id =
            own.is_none() || first_tmdb_token(&[stem]).is_some() || extract_imdb_id(stem).is_some();
        Self {
            folder,
            has_own_id,
            rest: (own.is_none() && info.episode_label.is_empty())
                .then(|| normalize_title_key(file)),
            title: own.or_else(|| Title::of(show)),
            part: DISC_HINT.find(stem).map(|span| {
                let part = stem[span].chars().filter(|c| c.is_alphanumeric());
                part.collect::<String>().to_lowercase()
            }),
            season,
            episode: info.episode_label,
            code: uses_codes(scraper)
                .then(|| extract_jav_code(stem))
                .flatten(),
            tmdb: first_tmdb_token(&names).map(|token| token.id),
            imdb: names.iter().find_map(|name| extract_imdb_id(name)),
        }
    }
}

/// Whether both files, each given as its folder below the library and its name, are certain
/// to be the same film or the same episode. Folders count only for what the file names leave
/// open, because a better version often lies in a folder for downloads at first.
#[must_use]
pub fn is_same_work(one: (&str, &str), other: (&str, &str), scraper: &str) -> bool {
    let (one, other) = (Work::of(one, scraper), Work::of(other, scraper));
    let is_same_id = (one.has_own_id || other.has_own_id)
        && (one.tmdb.is_some() && one.tmdb == other.tmdb
            || one.imdb.is_some() && one.imdb == other.imdb);
    let is_same_title = match (&one.title, &other.title) {
        (Some(one), Some(other)) => {
            (&one.words, &one.numbers) == (&other.words, &other.numbers)
                && agree(one.year, other.year)
        }
        (None, None) => one.folder == other.folder,
        _ => false,
    };
    (is_same_id || is_same_title)
        && (one.season, one.episode) == (other.season, other.episode)
        && one.part == other.part
        && one.rest == other.rest
        && agree(one.code, other.code)
        && agree(one.tmdb, other.tmdb)
        && agree(one.imdb, other.imdb)
}

/// Whether two names do not contradict each other.
fn agree<T: PartialEq>(one: Option<T>, other: Option<T>) -> bool {
    one.zip(other).is_none_or(|(one, other)| one == other)
}
