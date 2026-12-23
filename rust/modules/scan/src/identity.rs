//! What a path says about its movie (DIFF-111).

use mt_localmeta::{detect_special_parent_levels, split_path};
use mt_naming::py::path_stem;
use mt_naming::{
    clean_folder_name, extract_imdb_id, first_tmdb_token, is_same_work, is_season_folder,
    parse_anime_filename, season_from_folder, MediaType,
};

use crate::item::release_code;
use crate::walk::{normalize, Library};

/// Two paths with equal identities would be scraped as the same movie or episode.
///
/// Names are compared as cleaned for searching, so years, release groups and resolutions
/// make no difference: scraping ignores them as well.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Identity {
    /// Never scraped, whatever it belongs to.
    Extra,
    Main {
        title: String,
        /// The folder scraping searches for.
        folder: String,
        code: Option<String>,
        season_and_episode: Option<(i64, String)>,
        tmdb: Option<(i64, Option<MediaType>)>,
        imdb: Option<String>,
    },
}

impl Identity {
    pub(crate) fn of(library: &Library, path: &str) -> Self {
        let (folder, file) = place(library, path);
        if detect_special_parent_levels(folder).is_some() {
            return Self::Extra;
        }
        let (parent, name) = split_path(folder);
        let (parent, stem) = (split_path(parent).1, path_stem(file));
        let searched = if is_season_folder(name) && parent != "." {
            parent
        } else {
            name
        };
        let info = parse_anime_filename(file);
        let folder = clean_folder_name(searched);
        let title = Some(clean_folder_name(&info.clean_title));
        let season = season_from_folder(name).or(info.season).unwrap_or(1);
        let label = info.episode_label;
        let season_and_episode = (!label.is_empty()).then_some((season, label));
        // `S01E05` passes for the code `S-01`.
        let has_code = library.uses_javdatabase() || season_and_episode.is_none();
        let code = [name, stem]
            .into_iter()
            .filter(|_| has_code)
            .find_map(|name| release_code(library, name));
        let names = [name, parent, stem];
        Self::Main {
            title: title
                .filter(|title| !title.is_empty())
                .unwrap_or_else(|| folder.clone()),
            folder,
            code: code.map(|found| found.code),
            season_and_episode,
            tmdb: first_tmdb_token(&names).map(|token| (token.id, token.media_type)),
            imdb: names.iter().find_map(|name| extract_imdb_id(name)),
        }
    }
}

/// Whether files with these paths are certain to be versions of the same movie or episode.
/// Extras never are, because every movie has a `Trailer`.
pub(crate) fn is_same_movie(library: &Library, one: &str, other: &str) -> bool {
    let places = [one, other].map(|path| place(library, path));
    let is_extra = |(folder, _): &(&str, &str)| detect_special_parent_levels(folder).is_some();
    !places.iter().any(is_extra) && is_same_work(places[0], places[1], &library.scraper)
}

/// The folder below the library, and the name of the file.
fn place<'a>(library: &Library, path: &'a str) -> (&'a str, &'a str) {
    let root = normalize(&library.media_root);
    let relative = path.strip_prefix(&root).unwrap_or(path);
    split_path(relative.trim_start_matches('/'))
}
