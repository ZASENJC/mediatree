//! Metadata found on disk next to media files.

#![forbid(unsafe_code)]

mod artwork;
mod audio;
mod covers;
mod folders;
mod fs;
mod nfo;
mod related;
#[cfg(test)]
mod tests;

pub use artwork::{
    find_local_episode_still, find_nfo_file, find_own_cover, find_video_nfo, COVER_NAMES,
    EPISODE_IMAGE_MARKERS, IMAGE_EXTS, NFO_NAMES,
};
pub use audio::{
    count_videos, find_external_audio_tracks, search_dirs, AudioTrack, FolderAudio,
    SUBTITLE_DIR_NAMES,
};
pub use covers::{is_named_cover, CoverFinder, Covers};
pub use folders::{
    build_local_metadata, detect_special_parent_levels, extract_year_from_name, should_skip_dir,
    LocalMetadata,
};
pub use fs::{join, split_path, DirCache, DiskFs, Entry, EntryKind, Listing, MediaFs, Stat};
pub use nfo::{parse_nfo, Nfo};
pub use related::{guess_language, match_score, RelatedName};
