//! Covers, NFO files and episode stills next to a video.

use mt_naming::py::path_stem;

use crate::fs::{join, split_path, DirCache, EntryKind, Listing};

/// Best cover first. Python iterated a set here, so its choice changed between restarts.
pub const COVER_NAMES: [&str; 16] = [
    "poster.jpg",
    "poster.png",
    "cover.jpg",
    "cover.png",
    "folder.jpg",
    "folder.png",
    "movie-poster.jpg",
    "movie-poster.png",
    "season-poster.jpg",
    "season-poster.png",
    "banner.jpg",
    "banner.png",
    "fanart.jpg",
    "fanart.png",
    "backdrop.jpg",
    "backdrop.png",
];

pub const NFO_NAMES: [&str; 2] = ["movie.nfo", "tvshow.nfo"];
pub const IMAGE_EXTS: [&str; 4] = [".jpg", ".jpeg", ".png", ".webp"];
/// Best cover first, as in [`COVER_NAMES`].
const OWN_COVER_ENDINGS: [&str; 11] = [
    "-poster",
    ".poster",
    "-cover",
    ".cover",
    "",
    "-thumb",
    ".thumb",
    "-fanart",
    ".fanart",
    "-backdrop",
    ".backdrop",
];
pub const EPISODE_IMAGE_MARKERS: [&str; 3] = ["cover", "still", "thumb"];

pub(crate) fn exists(listing: &Listing, name: &str) -> bool {
    let entry = listing.get(name);
    entry.is_some_and(|entry| entry.kind != EntryKind::Broken)
}

/// The cover named after a video, for one that shares its folder with unrelated films
/// (DIFF-122): `<stem>-poster.jpg`, `<stem>.jpg`, `<stem>-fanart.jpg` and the like.
#[must_use]
pub(crate) fn find_own_cover(dirs: &mut DirCache<'_>, video_path: &str) -> Option<String> {
    let (folder, _) = split_path(video_path);
    let stem = path_stem(video_path);
    let listing = dirs.list(folder)?;
    let mut found = own_cover_names(stem).filter(|name| listing.has_file(name));
    found.next().map(|name| join(folder, &name))
}

pub(crate) fn own_cover_names(stem: &str) -> impl Iterator<Item = String> + '_ {
    let name = move |ending| IMAGE_EXTS.map(|extension| format!("{stem}{ending}{extension}"));
    OWN_COVER_ENDINGS.into_iter().flat_map(name)
}

/// The NFO file describing a folder.
///
/// Among several videos only `movie.nfo` and `tvshow.nfo` do; any other one describes a
/// single video and would give all of them its title.
#[must_use]
pub fn find_nfo_file(dirs: &mut DirCache<'_>, folder: &str, lone_video: bool) -> Option<String> {
    let listing = dirs.list(folder)?;
    let mut names = NFO_NAMES.into_iter().filter(|name| exists(&listing, name));
    let mut others = listing.entries().iter().map(|entry| entry.name.as_str());
    let other =
        || others.find(|name| lone_video && name.ends_with(".nfo") && exists(&listing, name));
    names.next().or_else(other).map(|name| join(folder, name))
}

/// The NFO that describes one video among others, `<stem>.nfo`.
#[must_use]
pub fn find_video_nfo(dirs: &mut DirCache<'_>, video_path: &str) -> Option<String> {
    let (folder, _) = split_path(video_path);
    let name = format!("{}.nfo", path_stem(video_path));
    let listing = dirs.list(folder)?;
    listing.has_file(&name).then(|| join(folder, &name))
}

/// The still of one episode: `<stem>.jpg`, then `<stem>.cover.jpg` and the like.
#[must_use]
pub fn find_local_episode_still(dirs: &mut DirCache<'_>, video_path: &str) -> Option<String> {
    let (folder, _) = split_path(video_path);
    let stem = path_stem(video_path);
    let listing = dirs.list(folder)?;
    let plain = IMAGE_EXTS.iter().map(|ext| format!("{stem}{ext}"));
    let marked = EPISODE_IMAGE_MARKERS.iter().flat_map(|marker| {
        IMAGE_EXTS
            .iter()
            .map(move |ext| format!("{stem}.{marker}{ext}"))
    });
    plain
        .chain(marked)
        .find(|name| listing.has_file(name))
        .map(|name| join(folder, &name))
}
