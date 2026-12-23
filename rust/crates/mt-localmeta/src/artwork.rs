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

fn pick<'a>(listing: &'a Listing, names: &[&'a str], extensions: &[&str]) -> Option<&'a str> {
    let exists = |name: &str| {
        listing
            .get(name)
            .is_some_and(|entry| entry.kind != EntryKind::Broken)
    };
    names.iter().copied().find(|name| exists(name)).or_else(|| {
        extensions.iter().find_map(|extension| {
            listing
                .entries()
                .iter()
                .map(|entry| entry.name.as_str())
                .find(|name| name.ends_with(extension) && exists(name))
        })
    })
}

/// The cover image in a folder.
#[must_use]
pub fn find_cover(dirs: &mut DirCache<'_>, folder: &str) -> Option<String> {
    let listing = dirs.list(folder)?;
    pick(&listing, &COVER_NAMES, &[".jpg", ".png"]).map(|name| join(folder, name))
}

/// The cover named after a video, for one that shares its folder with unrelated films
/// (DIFF-122): `<stem>-poster.jpg`, `<stem>.jpg`, `<stem>-fanart.jpg` and the like.
#[must_use]
pub fn find_own_cover(dirs: &mut DirCache<'_>, video_path: &str) -> Option<String> {
    let (folder, _) = split_path(video_path);
    let stem = path_stem(video_path);
    let listing = dirs.list(folder)?;
    let names = OWN_COVER_ENDINGS.iter().flat_map(|ending| {
        IMAGE_EXTS
            .iter()
            .map(move |extension| format!("{stem}{ending}{extension}"))
    });
    let mut found = names.filter(|name| listing.has_file(name));
    found.next().map(|name| join(folder, &name))
}

/// The nearest cover from `folder` up to and including `media_root`.
#[must_use]
pub fn find_cover_recursive(
    dirs: &mut DirCache<'_>,
    folder: &str,
    media_root: &str,
) -> Option<String> {
    let mut current = folder;
    loop {
        let inside = current
            .strip_prefix(media_root)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/') || media_root == "/");
        if !inside {
            return None;
        }
        if let Some(cover) = find_cover(dirs, current) {
            return Some(cover);
        }
        if current == media_root {
            return None;
        }
        current = split_path(current).0;
    }
}

/// The NFO file describing a folder.
///
/// Among several videos only `movie.nfo` and `tvshow.nfo` do; any other one describes a
/// single video and would give all of them its title.
#[must_use]
pub fn find_nfo_file(dirs: &mut DirCache<'_>, folder: &str, lone_video: bool) -> Option<String> {
    let listing = dirs.list(folder)?;
    let extensions: &[&str] = if lone_video { &[".nfo"] } else { &[] };
    pick(&listing, &NFO_NAMES, extensions).map(|name| join(folder, name))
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
