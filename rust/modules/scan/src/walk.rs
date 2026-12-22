//! The walk over a media library (Python: `scanner.scan_media`).

use std::collections::BTreeSet;
use std::ops::ControlFlow;

use mt_localmeta::{
    detect_special_parent_levels, join, should_skip_dir, split_path, DirCache, EntryKind, Listing,
    MediaFs,
};
use mt_naming::py::lower_suffix;
use mt_naming::VIDEO_EXTS;

use storage_api::args::UpsertItem;

use crate::item::Folder;
use crate::record::is_mount;
use crate::time::local_zone;

/// A media library to scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Library {
    /// The path as configured; it is the library's key in every table.
    pub media_root: String,
    /// Whether the library's scraper is `javdatabase`, which wants explicit codes.
    pub uses_javdatabase: bool,
}

/// A folder that holds videos.
pub(crate) struct VideoFolder<'a> {
    pub path: &'a str,
    /// Relative to the media root, `.` for the root itself.
    pub levels: &'a str,
    pub special_parent_levels: Option<String>,
    pub listing: &'a Listing,
    pub videos: Vec<&'a str>,
}

/// Visits every video until `emit` breaks: a folder's own files, then its subfolders, by name.
/// Returns the mounts it has seen, which may include the media root.
pub(crate) fn walk_library(
    fs: &dyn MediaFs,
    library: &Library,
    emit: &mut dyn FnMut(UpsertItem) -> ControlFlow<()>,
) -> BTreeSet<String> {
    let root = normalize(&library.media_root);
    let zone = local_zone();
    walk_folders(&mut DirCache::new(fs), &root, &mut |dirs, found| {
        let folder = Folder {
            library,
            zone: &zone,
            root: &root,
            name: split_path(found.path).1,
            path: found.path,
            levels: found.levels,
            special_parent_levels: found.special_parent_levels,
        };
        folder.emit_items(dirs, found.listing, &found.videos, emit)
    })
}

/// The path of every video [`walk_library`] would visit.
pub(crate) fn list_videos(fs: &dyn MediaFs, media_root: &str) -> Vec<String> {
    let mut paths = Vec::new();
    let mut dirs = DirCache::new(fs);
    walk_folders(&mut dirs, &normalize(media_root), &mut |_, folder| {
        paths.extend(folder.videos.iter().map(|video| join(folder.path, video)));
        ControlFlow::Continue(())
    });
    paths
}

/// Extras directly under the media root are left out, and so are hidden and system folders.
/// Links to directories are not followed.
fn walk_folders<'fs>(
    dirs: &mut DirCache<'fs>,
    root: &str,
    visit: &mut dyn FnMut(&mut DirCache<'fs>, VideoFolder<'_>) -> ControlFlow<()>,
) -> BTreeSet<String> {
    let mut mounts = BTreeSet::new();
    let mut pending = vec![(root.to_owned(), String::from("."))];
    while let Some((path, levels)) = pending.pop() {
        let Some(listing) = dirs.list(&path) else {
            continue;
        };
        if is_mount(dirs.fs(), &path) == Some(true) {
            mounts.insert(path.clone());
        }
        let videos = videos(&listing);
        let special_parent_levels = detect_special_parent_levels(&levels);
        if special_parent_levels.as_deref() == Some("") {
            if !videos.is_empty() {
                tracing::info!(
                    "Scan skip root-level sp folder: media_root='{root}' folder='{levels}'"
                );
            }
            continue;
        }
        pending.extend(subfolders(&listing).rev().map(|name| {
            // Stored levels never contain a backslash, even when the folder's name does.
            let level = name.replace('\\', "/");
            let child = match levels.as_str() {
                "." => level,
                _ => format!("{levels}/{level}"),
            };
            (join(&path, name), child)
        }));
        if videos.is_empty() {
            continue;
        }
        let folder = VideoFolder {
            path: &path,
            levels: &levels,
            special_parent_levels,
            listing: &listing,
            videos,
        };
        if visit(dirs, folder).is_break() {
            break;
        }
    }
    mounts
}

fn videos(listing: &Listing) -> Vec<&str> {
    listing
        .files()
        .filter(|name| VIDEO_EXTS.contains(&lower_suffix(name).as_str()))
        .collect()
}

fn subfolders(listing: &Listing) -> impl DoubleEndedIterator<Item = &str> {
    listing
        .entries()
        .iter()
        .filter(|entry| entry.kind == EntryKind::Dir && !entry.is_symlink)
        .map(|entry| entry.name.as_str())
        .filter(|name| !should_skip_dir(name))
}

/// `str(Path(path))`, except that an empty path stays empty and so matches nothing.
pub(crate) fn normalize(path: &str) -> String {
    let parts: Vec<_> = path
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    let prefix = if path.starts_with('/') { "/" } else { "" };
    format!("{prefix}{}", parts.join("/"))
}
