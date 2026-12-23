//! What folder names and folder contents say about a media item.

use mt_naming::py::{parse_int, strip};
use mt_naming::py_regex;

use crate::artwork::find_nfo_file;
use crate::fs::DirCache;
use crate::nfo::{parse_nfo, Nfo};

pub(crate) const SKIP_DIRS: [&str; 4] = [".DS_Store", "__MACOSX", "Thumbs.db", ".Trashes"];

pub(crate) const SPECIAL_DIR_NAMES: [&str; 22] = [
    "sp",
    "sps",
    "special",
    "specials",
    "extra",
    "extras",
    "bonus",
    "bonuses",
    "featurette",
    "featurettes",
    "behind the scenes",
    "cm",
    "cms",
    "menu",
    "menus",
    "ncop",
    "nced",
    "pv",
    "pvs",
    "映像特典",
    "特典",
    "花絮",
];

py_regex! {
    BRACKETED_YEAR = r"[\(\[](\d{4})[\)\]]";
    SEPARATED_YEAR = r"(?:^|[._\-\s])(\d{4})(?:[._\-\s]|(?m:$))";
}

#[must_use]
pub fn should_skip_dir(name: &str) -> bool {
    name.starts_with('.') || SKIP_DIRS.contains(&name)
}

/// The release year in a folder name; a bracketed number counts whatever its value.
#[must_use]
pub fn extract_year_from_name(name: &str) -> Option<i64> {
    if let Some(year) = BRACKETED_YEAR.first_group(name) {
        return parse_int(year);
    }
    let name = name
        .replace("1080p", "")
        .replace("2160p", "")
        .replace("720p", "");
    SEPARATED_YEAR
        .first_group(&name)
        .and_then(parse_int)
        .filter(|year| (1888..=2030).contains(year))
}

/// Facts gathered from a folder without the network.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LocalMetadata {
    pub nfo: Option<Nfo>,
    pub detected_year: Option<i64>,
}

#[must_use]
pub fn build_local_metadata(
    dirs: &mut DirCache<'_>,
    folder: &str,
    folder_name: &str,
    lone_video: bool,
) -> LocalMetadata {
    let fs = dirs.fs();
    LocalMetadata {
        nfo: find_nfo_file(dirs, folder, lone_video).and_then(|path| parse_nfo(fs, &path)),
        detected_year: extract_year_from_name(folder_name).filter(|year| *year != 0),
    }
}

/// The levels above the first extras folder in `folder_levels`.
///
/// `None` means there is none; an empty string means it sits directly under the media root.
#[must_use]
pub fn detect_special_parent_levels(folder_levels: &str) -> Option<String> {
    let parts: Vec<_> = folder_levels
        .split(['/', '\\'])
        .map(strip)
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    parts
        .iter()
        .position(|part| SPECIAL_DIR_NAMES.contains(&part.to_lowercase().as_str()))
        .map(|index| parts[..index].join("/"))
}
