//! File-name parsing, code extraction and title matching.
//!
//! Pure functions ported from `anime_naming.py` and `title_match.py`.

#![forbid(unsafe_code)]

mod anime;
mod clean;
mod dashed;
mod ids;
mod infer;
mod loose;
mod matching;
pub mod py;
mod query;
mod same;
mod series;
#[cfg(test)]
mod tests;
mod year;

pub use anime::{
    clean_anime_title, episode_label, extract_episode_number, extract_episode_number_loose,
    has_episode_in_words, is_language_tag, is_technical_tag, is_year_token, normalize_title_key,
    parse_anime_filename, strip_known_extension, strip_language_suffix, strip_release_group,
    AnimeNameInfo, LANGUAGE_TAGS,
};
pub use clean::{
    clean_folder_name, extract_alpha, extract_cjk, extract_romaji, generate_folder_identifier,
};
pub use ids::{
    extract_code, extract_imdb_id, extract_jav_code, extract_tmdb_token, first_tmdb_token,
    remove_tmdb_id_token, MediaType, TmdbIdToken,
};
pub use infer::{
    dir_videos, folder_season_sort_key, has_complete_scraped_data, infer_season_number,
    infer_tmdb_media_type, is_season_folder, nfo_type, season_from_folder, DirVideos,
    MediaTypeHints, MediaTypeInference, ScrapedColumns, VIDEO_EXTS,
};
pub use loose::{is_loose_folder, is_same_film, title_and_year};
pub use matching::{candidate_title_matches, is_exact_title, title_matches};
pub use query::{build_search_queries, clean_search_title, is_specific_search_query};
pub use same::is_same_work;
pub use series::{episode_names, library_title, EpisodeName};
pub use year::{release_year, short_title, ReleaseYear, YearFit, YearOf};
