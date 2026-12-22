//! Builds the rows a scan writes.

use std::ops::ControlFlow;

use chrono::{DateTime, Local, TimeZone};
use mt_localmeta::{
    build_local_metadata, find_cover_recursive, find_local_episode_still, join, AudioTrack,
    DirCache, EntryKind, FolderAudio, Listing, LocalMetadata, Nfo,
};
use mt_naming::py::path_stem;
use mt_naming::{
    extract_code, extract_jav_code, generate_folder_identifier, parse_anime_filename,
    season_from_folder, AnimeNameInfo,
};
use mt_store::{py_json_dumps, Value};
use serde::Serialize;

use crate::walk::Library;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ContentRole {
    Main,
    /// An extra such as a creditless opening, shown with its parent folder.
    Special,
}

/// One video as `scan.upsert_movies` receives it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ScannedItem {
    pub path: String,
    pub code: String,
    pub title: Option<String>,
    /// The folder relative to the media root; `.` for the root itself.
    pub folder_levels: String,
    pub cover_local: Option<String>,
    pub media_root: String,
    /// JSON text, byte for byte what Python writes.
    pub local_metadata: String,
    pub clean_title: Option<String>,
    pub episode_number: Option<u32>,
    pub display_title: Option<String>,
    /// JSON text, byte for byte what Python writes.
    pub external_audio_tracks: String,
    pub content_role: ContentRole,
    pub special_parent_levels: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tmdb_type: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tmdb_episode: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tmdb_season: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub episode_still: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub episode_still_local: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_date: Option<String>,
    /// Minutes, from the NFO.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<i64>,
    /// The folder's modification time in local time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
}

/// A folder that holds videos.
pub(crate) struct Folder<'a> {
    pub library: &'a Library,
    pub root: &'a str,
    pub path: &'a str,
    pub name: &'a str,
    pub levels: &'a str,
    pub special_parent_levels: Option<String>,
}

/// What all videos of a folder share.
struct Shared {
    code: FolderCode,
    cover: Option<String>,
    created_at: Option<String>,
    local: LocalMetadata,
    audio: FolderAudio,
}

struct FolderCode {
    code: String,
    /// `false` when no release code was found and `code` is just the folder's name.
    is_release_code: bool,
    is_explicit: bool,
}

impl Folder<'_> {
    pub(crate) fn emit_items(
        &self,
        dirs: &mut DirCache<'_>,
        listing: &Listing,
        videos: &[&str],
        emit: &mut dyn FnMut(ScannedItem) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        let modified = dirs.fs().stat(self.path).ok().map(|stat| stat.modified);
        let shared = Shared {
            code: self.release_code(listing),
            cover: find_cover_recursive(dirs, self.path, self.root),
            created_at: modified
                .map(DateTime::<Local>::from)
                .and_then(|time| format_time(&time)),
            local: build_local_metadata(dirs, self.path, self.name, videos.len() == 1),
            audio: FolderAudio::collect(dirs, self.path),
        };
        for video in videos {
            let path = join(self.path, video);
            let still = find_local_episode_still(dirs, &path);
            emit(self.item(&shared, video, path, still))?;
        }
        ControlFlow::Continue(())
    }

    fn item(
        &self,
        shared: &Shared,
        video: &str,
        path: String,
        still: Option<String>,
    ) -> ScannedItem {
        let info = parse_anime_filename(video);
        let nfo = shared.local.nfo.as_ref();
        let local_metadata = py_json_dumps(&self.metadata_json(shared, &info));
        let mut item = ScannedItem {
            path,
            code: shared.code.code.clone(),
            title: None,
            folder_levels: self.levels.to_owned(),
            cover_local: shared.cover.clone(),
            media_root: self.library.media_root.clone(),
            local_metadata,
            clean_title: None,
            episode_number: None,
            display_title: None,
            external_audio_tracks: py_json_dumps(&Value::array(
                shared.audio.tracks_for(video).iter().map(track_json),
            )),
            content_role: ContentRole::Main,
            special_parent_levels: self.special_parent_levels.clone(),
            tmdb_type: None,
            tmdb_episode: None,
            tmdb_season: None,
            episode_still: still.clone(),
            episode_still_local: still,
            release_date: nfo.and_then(|nfo| nfo.premiered.clone()),
            duration: nfo.and_then(|nfo| nfo.runtime).filter(|m| *m != 0),
            created_at: shared.created_at.clone(),
        };
        if self.special_parent_levels.is_some() {
            let stem = path_stem(video).to_owned();
            item.content_role = ContentRole::Special;
            item.code.clone_from(&stem);
            item.clean_title = Some(stem.clone());
            item.display_title = Some(stem.clone());
            item.title = Some(stem);
        } else {
            self.name_main_item(&mut item, info, nfo, shared.code.is_release_code);
        }
        item
    }

    fn name_main_item(
        &self,
        item: &mut ScannedItem,
        info: AnimeNameInfo,
        nfo: Option<&Nfo>,
        has_release_code: bool,
    ) {
        let filled = |text: String| (!text.is_empty()).then_some(text);
        let nfo_title = nfo.and_then(|nfo| nfo.title.clone());
        let clean_title = filled(info.clean_title).or_else(|| nfo_title.clone());
        if let (false, Some(title)) = (has_release_code, &clean_title) {
            item.code.clone_from(title);
        }
        item.title = nfo_title.or_else(|| clean_title.clone());
        item.display_title = filled(info.display_title).or_else(|| clean_title.clone());
        item.clean_title = clean_title;
        if let Some(episode) = info.episode {
            item.episode_number = Some(episode);
            item.tmdb_type = Some("tv");
            item.tmdb_episode = Some(episode);
            item.tmdb_season = Some(season_from_folder(self.name).unwrap_or(1));
        }
    }

    /// The code in the folder's name, else the first one among its files.
    fn release_code(&self, listing: &Listing) -> FolderCode {
        let files = listing
            .entries()
            .iter()
            .filter(|entry| entry.kind != EntryKind::Dir)
            .map(|entry| path_stem(&entry.name));
        std::iter::once(self.name)
            .chain(files)
            .find_map(|name| self.code_in(name))
            .unwrap_or_else(|| FolderCode {
                code: generate_folder_identifier(self.name),
                is_release_code: false,
                is_explicit: false,
            })
    }

    fn code_in(&self, name: &str) -> Option<FolderCode> {
        let strict = self.library.uses_javdatabase;
        let explicit = strict.then(|| extract_jav_code(name)).flatten();
        let is_explicit = explicit.is_some();
        explicit
            .or_else(|| extract_code(name, strict))
            .map(|code| FolderCode {
                code,
                is_release_code: true,
                is_explicit,
            })
    }

    fn metadata_json(&self, shared: &Shared, info: &AnimeNameInfo) -> Value {
        let mut fields = Vec::new();
        if let Some(nfo) = &shared.local.nfo {
            fields.push(("nfo", nfo_json(nfo)));
        }
        if let Some(year) = shared.local.detected_year {
            fields.push(("detected_year", Value::Int(year)));
        }
        let episode = info.episode.map(|episode| Value::Int(episode.into()));
        fields.push((
            "anime_naming",
            Value::object([
                ("clean_title", text(&info.clean_title)),
                ("episode", episode.unwrap_or(Value::Null)),
                ("episode_label", text(&info.episode_label)),
                ("display_title", text(&info.display_title)),
            ]),
        ));
        if self.library.uses_javdatabase {
            fields.push(("jav_code_explicit", Value::Bool(shared.code.is_explicit)));
        }
        Value::object(fields)
    }
}

fn text(value: &str) -> Value {
    Value::String(value.to_owned())
}

fn nfo_json(nfo: &Nfo) -> Value {
    let string = |value: &Option<String>| value.as_deref().map(text);
    let actors = nfo.actors.iter().map(|name| text(name));
    let fields = [
        ("nfo_type", Some(text(&nfo.nfo_type))),
        ("title", string(&nfo.title)),
        ("original_title", string(&nfo.original_title)),
        ("plot", string(&nfo.plot)),
        ("year", nfo.year.map(Value::Int)),
        ("premiered", string(&nfo.premiered)),
        ("rating", nfo.rating.map(Value::Float)),
        ("runtime", nfo.runtime.map(Value::Int)),
        ("genre", string(&nfo.genre)),
        (
            "actors",
            (!nfo.actors.is_empty()).then(|| Value::array(actors)),
        ),
        ("director", string(&nfo.director)),
        ("studio", string(&nfo.studio)),
    ];
    let present = fields.into_iter();
    Value::object(present.filter_map(|(key, value)| Some((key, value?))))
}

fn track_json(track: &AudioTrack) -> Value {
    Value::object([
        ("path", text(&track.path)),
        ("name", text(&track.name)),
        ("source", text("external")),
        ("language", text(track.language)),
        ("codec", text(&track.codec)),
        ("format", text(&track.codec)),
        ("title", text(&track.title)),
        ("is_external", Value::Bool(true)),
    ])
}

/// `None` for the epoch itself, which file systems report when they have no time.
pub(crate) fn format_time<Tz: TimeZone>(time: &DateTime<Tz>) -> Option<String>
where
    Tz::Offset: std::fmt::Display,
{
    (time.timestamp() != 0 || time.timestamp_subsec_nanos() != 0)
        .then(|| time.format("%Y-%m-%d %H:%M:%S").to_string())
}
