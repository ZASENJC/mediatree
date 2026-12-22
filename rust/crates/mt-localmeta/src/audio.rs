//! Audio tracks stored next to a video.

use std::cmp::Reverse;
use std::collections::HashSet;

use mt_naming::py::{lower_suffix, path_stem};

use crate::fs::{join, split_path, DirCache};
use crate::related::{guess_language, match_score, RelatedName};

const AUDIO_EXTS: [&str; 7] = [".mka", ".aac", ".flac", ".opus", ".ac3", ".eac3", ".dts"];

/// Wider than `mt_naming::VIDEO_EXTS`: these also count as "another video in the folder".
const PLAYABLE_EXTS: [&str; 16] = [
    ".mp4", ".mkv", ".avi", ".mov", ".wmv", ".flv", ".webm", ".m4v", ".ts", ".m2ts", ".mts",
    ".rmvb", ".rm", ".mpg", ".mpeg", ".ogv",
];

pub const SUBTITLE_DIR_NAMES: [&str; 7] = [
    "Subs",
    "subs",
    "Subtitles",
    "subtitles",
    "Subtitle",
    "subtitle",
    "字幕",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioTrack {
    pub path: String,
    pub name: String,
    pub language: &'static str,
    /// The file extension without its dot; it doubles as the container format.
    pub codec: String,
    pub title: String,
}

/// The audio files that may belong to videos of one folder.
///
/// Collect once per folder, then ask for each of its videos.
#[derive(Debug, Clone, Default)]
pub struct FolderAudio {
    files: Vec<AudioFile>,
    single_video: bool,
}

#[derive(Debug, Clone)]
struct AudioFile {
    track: AudioTrack,
    related: RelatedName,
    beside_video: bool,
}

impl FolderAudio {
    #[must_use]
    pub fn collect(dirs: &mut DirCache<'_>, folder: &str) -> Self {
        let mut found: Vec<(String, String)> = Vec::new();
        for dir in search_dirs(dirs, folder) {
            let Some(listing) = dirs.list(&dir) else {
                continue;
            };
            found.extend(
                listing
                    .files()
                    .filter(|name| AUDIO_EXTS.contains(&lower_suffix(name).as_str()))
                    .map(|name| (dir.clone(), name.to_owned())),
            );
        }
        if found.is_empty() {
            return Self::default();
        }
        if found.len() > 1 {
            let mut seen = HashSet::new();
            found.retain(|(dir, name)| {
                let id = dirs.fs().stat(&join(dir, name)).map(|stat| stat.id);
                id.map_or(true, |id| seen.insert(id))
            });
        }
        found.sort_by_cached_key(|(dir, name)| {
            (split_path(dir).1.to_lowercase(), name.to_lowercase())
        });
        let single_video = count_videos(dirs, folder) <= 1;
        Self {
            files: found
                .into_iter()
                .map(|(dir, name)| AudioFile::new(&dir, name, dir == folder))
                .collect(),
            single_video,
        }
    }

    #[cfg(test)]
    pub(crate) fn paths(&self) -> Vec<&str> {
        self.files
            .iter()
            .map(|file| file.track.path.as_str())
            .collect()
    }

    /// The tracks for one video of the folder, best match first.
    #[must_use]
    pub fn tracks_for(&self, video_name: &str) -> Vec<AudioTrack> {
        if self.files.is_empty() {
            return Vec::new();
        }
        let video = RelatedName::new(path_stem(video_name));
        let mut scored: Vec<_> = self
            .files
            .iter()
            .filter_map(|file| {
                let score = match_score(&video, &file.related);
                let lone_pair =
                    self.single_video && file.beside_video && file.related.episode().is_none();
                match score {
                    0 if lone_pair => Some((20, &file.track)),
                    0 => None,
                    _ => Some((score, &file.track)),
                }
            })
            .collect();
        scored.sort_by_cached_key(|(score, track)| (Reverse(*score), track.name.to_lowercase()));
        scored.into_iter().map(|(_, track)| track.clone()).collect()
    }
}

impl AudioFile {
    fn new(dir: &str, name: String, beside_video: bool) -> Self {
        let stem = path_stem(&name).to_owned();
        Self {
            related: RelatedName::new(&stem),
            beside_video,
            track: AudioTrack {
                path: join(dir, &name),
                language: guess_language(&stem),
                codec: lower_suffix(&name).trim_start_matches('.').to_owned(),
                title: stem,
                name,
            },
        }
    }
}

/// How many videos a folder holds directly, counting more formats than the scan imports.
#[must_use]
pub fn count_videos(dirs: &mut DirCache<'_>, folder: &str) -> usize {
    dirs.list(folder).map_or(0, |listing| {
        listing
            .files()
            .filter(|name| PLAYABLE_EXTS.contains(&lower_suffix(name).as_str()))
            .count()
    })
}

/// Where sidecar subtitles and audio are looked for: the folder itself, then subtitle
/// folders in it and beside it, each with a subfolder named after the video's folder.
#[must_use]
pub fn search_dirs(dirs: &mut DirCache<'_>, folder: &str) -> Vec<String> {
    let (parent, folder_name) = split_path(folder);
    let mut found = vec![folder.to_owned()];
    for base in [folder, parent] {
        let Some(listing) = dirs.list(base) else {
            continue;
        };
        for name in SUBTITLE_DIR_NAMES {
            if !listing.has_dir(name) {
                continue;
            }
            let dir = join(base, name);
            let nested = dirs
                .list(&dir)
                .is_some_and(|listing| listing.has_dir(folder_name));
            let nested = nested.then(|| join(&dir, folder_name));
            for dir in [Some(dir), nested].into_iter().flatten() {
                if !found.contains(&dir) {
                    found.push(dir);
                }
            }
        }
    }
    found
}

/// The audio tracks for a single video; use [`FolderAudio`] for a whole folder.
#[must_use]
pub fn find_external_audio_tracks(dirs: &mut DirCache<'_>, video_path: &str) -> Vec<AudioTrack> {
    let (folder, name) = split_path(video_path);
    FolderAudio::collect(dirs, folder).tracks_for(name)
}
