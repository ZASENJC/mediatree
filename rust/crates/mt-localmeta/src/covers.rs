//! Which picture next to a video is its cover (DIFF-134).

use std::collections::HashMap;
use std::rc::Rc;

use mt_naming::py::{lower_suffix, path_stem};
use mt_naming::{has_episode_in_words, parse_anime_filename, VIDEO_EXTS};

use crate::artwork::{exists, find_own_cover, own_cover_names, COVER_NAMES};
use crate::fs::{join, split_path, DirCache};
use crate::related::{match_score, RelatedName};

/// The pictures that can be the cover of a video.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Covers {
    /// Named like a cover, or like the video if that is a film. It is better than a scraped one.
    pub named: Option<String>,
    /// Any other picture. It is only better than none.
    pub other: Option<String>,
}

impl Covers {
    fn named(named: Option<String>) -> Self {
        Self { named, other: None }
    }

    /// Only the picture named after the video, for one among unrelated films (DIFF-122).
    pub fn own(dirs: &mut DirCache<'_>, video_path: &str, is_episode: bool) -> Self {
        let own = find_own_cover(dirs, video_path);
        if is_episode {
            Self {
                named: None,
                other: own,
            }
        } else {
            Self::named(own)
        }
    }
}

/// Finds covers, and reads each folder only once. Use a new one for every scan.
#[derive(Debug, Default)]
pub struct CoverFinder {
    folders: HashMap<String, Rc<Pictures>>,
}

/// What a folder has for the videos in and below it.
#[derive(Debug, Default)]
struct Pictures {
    named: Option<String>,
    others: Vec<Picture>,
}

#[derive(Debug)]
struct Picture {
    path: String,
    name: RelatedName,
    /// How well it fits the best of the videos beside it.
    best: u32,
}

impl CoverFinder {
    /// `media_root` is the last folder where to look.
    ///
    /// The picture named after an episode is a still, so it is only the first of the others.
    pub fn find(
        &mut self,
        dirs: &mut DirCache<'_>,
        video_path: &str,
        media_root: &str,
        is_episode: bool,
    ) -> Covers {
        let folders = self.above(dirs, video_path, media_root);
        let mut named = folders.iter().map(|folder| folder.named.clone());
        let beside = named.next().flatten();
        if beside.is_some() {
            return Covers::named(beside);
        }
        let own = Covers::own(dirs, video_path, is_episode);
        if own.named.is_some() {
            return own;
        }
        let above = named.flatten().next();
        if above.is_some() {
            return Covers::named(above);
        }
        Covers {
            named: None,
            other: own.other.or_else(|| other(&folders, video_path)),
        }
    }

    /// The folder of the video and those above it.
    fn above(
        &mut self,
        dirs: &mut DirCache<'_>,
        video_path: &str,
        media_root: &str,
    ) -> Vec<Rc<Pictures>> {
        let is_inside = |folder: &str| {
            let rest = folder.strip_prefix(media_root);
            rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/') || media_root == "/")
        };
        let mut found = Vec::new();
        let mut folder = split_path(video_path).0;
        while is_inside(folder) {
            let pictures = self.folders.get(folder).cloned();
            let pictures = pictures.unwrap_or_else(|| {
                let pictures = Rc::new(Pictures::read(dirs, folder));
                self.folders.insert(folder.to_owned(), Rc::clone(&pictures));
                pictures
            });
            found.push(pictures);
            if folder == media_root {
                break;
            }
            folder = split_path(folder).0;
        }
        found
    }
}

impl Pictures {
    fn read(dirs: &mut DirCache<'_>, folder: &str) -> Self {
        let Some(listing) = dirs.list(folder) else {
            return Self::default();
        };
        let named = COVER_NAMES.into_iter().find(|name| exists(&listing, name));
        let mut pictures = Self {
            named: named.map(|name| join(folder, name)),
            others: Vec::new(),
        };
        let names = || listing.entries().iter().map(|entry| entry.name.as_str());
        let others = [".jpg", ".png"].map(|extension| {
            let is_other = move |name: &&str| name.ends_with(extension);
            names()
                .filter(is_other)
                .filter(|name| !COVER_NAMES.contains(name))
        });
        let mut videos = None;
        for name in others
            .into_iter()
            .flatten()
            .filter(|name| exists(&listing, name))
        {
            let videos = videos.get_or_insert_with(|| {
                let is_video = |name: &&str| VIDEO_EXTS.contains(&lower_suffix(name).as_str());
                let videos = names().filter(is_video);
                videos
                    .map(|name| RelatedName::new(path_stem(name)))
                    .collect::<Vec<_>>()
            });
            let path = join(folder, name);
            let name = RelatedName::new(path_stem(name));
            let scores = videos.iter().map(|video| match_score(video, &name));
            let best = scores.max().unwrap_or(0);
            pictures.others.push(Picture { path, name, best });
        }
        pictures
    }
}

/// The nearest picture that does not belong to another video.
fn other(folders: &[Rc<Pictures>], video_path: &str) -> Option<String> {
    if folders.iter().all(|folder| folder.others.is_empty()) {
        return None;
    }
    let video = RelatedName::new(path_stem(video_path));
    let beside = split_path(video_path).0;
    let is_free = |picture: &&Picture| {
        let score = match split_path(&picture.path).0 == beside {
            true => match_score(&video, &picture.name),
            false => 0,
        };
        let episodes = video.episode().zip(picture.name.episode());
        score >= picture.best && episodes.is_none_or(|(own, other)| own == other)
    };
    let mut pictures = folders.iter().flat_map(|folder| &folder.others);
    pictures.find(is_free).map(|picture| picture.path.clone())
}

/// Whether a stored cover goes before a scraped one, see [`Covers::named`].
#[must_use]
pub fn is_named_cover(picture: &str, video_path: &str) -> bool {
    let (name, video) = (split_path(picture).1, split_path(video_path).1);
    let is_own = || own_cover_names(path_stem(video)).any(|own| own == name);
    let is_film =
        || parse_anime_filename(video).episode_label.is_empty() && !has_episode_in_words(video);
    COVER_NAMES.contains(&name) || is_own() && is_film()
}
