//! The videos of a library as they were at one moment, although files may be renamed while the
//! folders are read. Otherwise a file could show up under two names or under none, and the
//! progress of one movie would go to another.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::mem;
use std::ops::ControlFlow;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime};

use mt_localmeta::{join, split_path, Listing, MediaFs};
use storage_api::args::Fingerprint;

use crate::cleanup::probe_media_root;
use crate::offline::is_not_found;
use crate::pairing::{content, instance, Files};
use crate::record::fingerprint;
use crate::walk::{subfolders, walk_folders, Folders};

/// Before each new look at the folders that have changed.
const PAUSES: [Duration; 4] = [
    Duration::ZERO,
    Duration::from_millis(100),
    Duration::from_millis(300),
    Duration::from_secs(1),
];

/// Changes that follow each other faster than this may leave a folder with the same time.
const TICK: Duration = Duration::from_millis(20);

/// Empty when the media root is not available.
#[derive(Default)]
pub(crate) struct Videos {
    pub files: Files,
    /// The folders that have changed with every look.
    pub unsettled: HashSet<String>,
}

/// Lists the videos below `root`. Folders that change meanwhile are read again. `expected` has
/// the files that were there when the last scan ended.
pub(crate) fn list_videos(fs: &dyn MediaFs, root: &str, expected: &Files) -> Videos {
    if probe_media_root(fs, root).is_some() {
        return Videos::default();
    }
    let mut look = Look {
        fs,
        folders: HashMap::new(),
        before: HashMap::new(),
    };
    look.read(root);
    for pause in PAUSES {
        let doubtful = look.doubtful();
        if doubtful.is_empty() {
            return look.finish(doubtful);
        }
        thread::sleep(pause);
        let before = look.forget(&doubtful);
        look.read(root);
        // Most often it was a cover, or videos that are being downloaded.
        if look.has_only_gained(&before) && !look.is_in_between(expected) {
            return look.finish(HashSet::new());
        }
    }
    let unsettled = look.doubtful();
    look.finish(unsettled)
}

struct Look<'fs> {
    fs: &'fs dyn MediaFs,
    folders: HashMap<String, Folder>,
    /// What was read before and is still good.
    before: HashMap<String, Folder>,
}

struct Folder {
    /// When it was changed last. This is asked before the listing is read.
    modified: Option<SystemTime>,
    /// That was so recently that the time says nothing about later changes.
    is_fresh: bool,
    listing: Option<Arc<Listing>>,
    /// By path; `None` for one that was gone again.
    videos: BTreeMap<String, Option<Video>>,
}

#[derive(Clone, Copy)]
struct Video {
    file: Fingerprint,
    /// Whether the file has other names.
    has_links: bool,
}

impl Folders for Look<'_> {
    fn list(&mut self, path: &str) -> Option<Arc<Listing>> {
        let known = self.before.remove(path);
        let folder = known.unwrap_or_else(|| {
            let modified = modified(self.fs, path);
            Folder {
                modified,
                is_fresh: modified.is_some_and(is_fresh),
                listing: Listing::read(self.fs, path).map(Arc::new),
                videos: BTreeMap::new(),
            }
        });
        let listing = folder.listing.clone();
        self.folders.insert(path.to_owned(), folder);
        listing
    }
}

impl Look<'_> {
    /// Goes through the library and reads what is not known yet.
    fn read(&mut self, root: &str) {
        self.before = mem::take(&mut self.folders);
        walk_folders(self, root, &mut |look, found| {
            let fs = look.fs;
            let folder = look.folders.get_mut(found.path);
            if let Some(folder) = folder.filter(|folder| folder.videos.is_empty()) {
                let paths = found.videos.iter().map(|name| join(found.path, name));
                let videos = paths.filter_map(|path| Some((video(fs, &path)?, path)));
                folder.videos = videos.map(|(video, path)| (path, video)).collect();
            }
            ControlFlow::Continue(())
        });
        self.before.clear();
    }

    /// The folders that may not have been as they look.
    fn doubtful(&self) -> HashSet<String> {
        let mut doubtful = HashSet::new();
        let mut seen: HashMap<_, &str> = HashMap::new();
        for (path, folder) in &self.folders {
            let mut videos = folder.videos.values();
            if self.has_changed(path, folder) || videos.any(Option::is_none) {
                doubtful.insert(path.clone());
            }
            for video in folder
                .videos
                .values()
                .flatten()
                .filter(|video| !video.has_links)
            {
                // A file with one name has got another one.
                if let Some(other) = seen.insert(instance(&video.file), path) {
                    doubtful.extend([other, path].map(str::to_owned));
                }
            }
        }
        doubtful
    }

    /// Whether a folder may have changed since it was read.
    fn has_changed(&self, path: &str, folder: &Folder) -> bool {
        folder.is_fresh || modified(self.fs, path) != folder.modified
    }

    /// Whether files may just be getting other names: in a folder that still changes, one is
    /// there twice, or one that was there is nowhere now. Two looks may both have met that.
    fn is_in_between(&self, expected: &Files) -> bool {
        let folders = self.folders.iter();
        let changing: HashSet<&str> = folders
            .filter(|(path, folder)| self.has_changed(path, folder))
            .map(|(path, _)| path.as_str())
            .collect();
        if changing.is_empty() {
            return false;
        }
        let is_changing = |path: &str| changing.contains(split_path(path).0);
        let videos = self.folders.values().flat_map(|folder| &folder.videos);
        let videos = videos.filter_map(|(path, video)| Some((path.as_str(), video.as_ref()?)));
        let videos: HashMap<_, _> = videos.collect();
        let mut seen = HashMap::new();
        let is_twice = videos.iter().any(|(path, video)| {
            let other = seen.insert(instance(&video.file), *path);
            !video.has_links && other.is_some_and(|other| is_changing(path) || is_changing(other))
        });
        let there: HashSet<_> = videos.values().map(|video| content(&video.file)).collect();
        let known: HashSet<_> = expected.values().map(instance).collect();
        let is_nowhere = |(path, file): (&String, &Fingerprint)| {
            let mut folders = path.rmatch_indices('/').map(|(end, _)| &path[..end]);
            let now = videos.get(path.as_str());
            now.is_none_or(|now| known.contains(&instance(&now.file)))
                && !there.contains(&content(file))
                && folders.any(|folder| changing.contains(folder))
        };
        is_twice || expected.iter().any(is_nowhere)
    }

    fn forget(&mut self, folders: &HashSet<String>) -> Vec<(String, Folder)> {
        let folders = folders.iter();
        folders
            .filter_map(|path| self.folders.remove_entry(path))
            .collect()
    }

    /// Whether all that these folders had in an earlier look is still there, and what they
    /// have besides does not come from another folder.
    fn has_only_gained(&self, before: &[(String, Folder)]) -> bool {
        let mut new = HashMap::new();
        for (path, before) in before {
            let Some(now) = self.folders.get(path) else {
                return false;
            };
            let names = |folder: &Folder| -> HashSet<String> {
                let listing = folder.listing.iter();
                let names = listing.flat_map(|listing| subfolders(listing));
                names.map(str::to_owned).collect()
            };
            let mut videos = before.videos.iter();
            let is_there = videos.all(|(path, before)| {
                let now = now.videos.get(path);
                now.is_some_and(|now| is_same_file(self.fs, path, *now, *before))
            });
            if !is_there || !names(now).is_superset(&names(before)) {
                return false;
            }
            for (path, video) in &now.videos {
                match video {
                    _ if before.videos.contains_key(path) => {}
                    Some(video) if video.has_links => {}
                    Some(video) => drop(new.insert(instance(&video.file), path)),
                    None => return false,
                }
            }
        }
        let videos = self.folders.values().flat_map(|folder| &folder.videos);
        let mut videos = videos.filter_map(|(path, video)| Some((path, video.as_ref()?)));
        videos.all(|(path, video)| {
            new.get(&instance(&video.file))
                .is_none_or(|new| *new == path)
        })
    }

    fn finish(self, unsettled: HashSet<String>) -> Videos {
        let videos = self.folders.into_values().flat_map(|folder| folder.videos);
        let files = videos.filter_map(|(path, video)| Some((path, video?.file)));
        Videos {
            files: files.collect(),
            unsettled,
        }
    }
}

fn modified(fs: &dyn MediaFs, folder: &str) -> Option<SystemTime> {
    Some(fs.stat(folder).ok()?.modified)
}

fn is_fresh(modified: SystemTime) -> bool {
    SystemTime::now() < modified + TICK
}

fn is_same_file(fs: &dyn MediaFs, path: &str, now: Option<Video>, before: Option<Video>) -> bool {
    let (Some(now), Some(before)) = (now, before) else {
        return now.is_none() && before.is_none();
    };
    now.file.inode == before.file.inode || !has_fixed_number(fs, path)
}

/// Some file systems give a file another inode every time.
pub(crate) fn has_fixed_number(fs: &dyn MediaFs, path: &str) -> bool {
    let number = || Some(fs.stat(path).ok()?.id);
    number() == number()
}

/// `None` when nothing can be said about the file.
fn video(fs: &dyn MediaFs, path: &str) -> Option<Option<Video>> {
    match fs.stat(path) {
        Ok(stat) => Some(Some(Video {
            file: fingerprint(&stat),
            has_links: stat.links > 1,
        })),
        Err(error) => is_not_found(&error).then_some(None),
    }
}
