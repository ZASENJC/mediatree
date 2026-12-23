//! Builds the rows a scan writes.

use std::ops::ControlFlow;

use jiff::tz::TimeZone;
use mt_localmeta::{
    build_local_metadata, find_local_episode_still, find_own_cover, join, AudioTrack, CoverFinder,
    Covers, DirCache, EntryKind, FolderAudio, Listing, LocalMetadata, Nfo,
};
use mt_naming::py::path_stem;
use mt_naming::{
    extract_code, extract_jav_code, generate_folder_identifier, is_loose_folder,
    parse_anime_filename, season_from_folder, AnimeNameInfo,
};
use mt_store::{py_json_dumps, Value};
use storage_api::args::UpsertItem;

use crate::time::folder_time;
use crate::walk::Library;

/// A folder that holds videos.
pub(crate) struct Folder<'a> {
    pub library: &'a Library,
    pub zone: &'a TimeZone,
    pub root: &'a str,
    pub path: &'a str,
    pub name: &'a str,
    pub levels: &'a str,
    pub special_parent_levels: Option<String>,
}

/// What all videos of a folder share. In a loose folder the code is that of one video.
struct Shared {
    code: FolderCode,
    created_at: Option<String>,
    local: LocalMetadata,
    audio: FolderAudio,
}

pub(crate) struct FolderCode {
    pub code: String,
    /// `false` when no release code was found and `code` is just the folder's name.
    is_release_code: bool,
    is_explicit: bool,
}

impl Folder<'_> {
    pub(crate) fn emit_items(
        &self,
        dirs: &mut DirCache<'_>,
        covers: &mut CoverFinder,
        listing: &Listing,
        videos: &[&str],
        emit: &mut dyn FnMut(UpsertItem) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        let modified = dirs.fs().stat(self.path).ok().map(|stat| stat.modified);
        let is_loose = self.special_parent_levels.is_none()
            && is_loose_folder(self.levels, videos, &self.library.scraper);
        let mut shared = Shared {
            code: self.folder_code(listing),
            created_at: modified.and_then(|modified| folder_time(modified, self.zone)),
            local: build_local_metadata(dirs, self.path, self.name, videos.len() == 1),
            audio: FolderAudio::collect(dirs, self.path),
        };
        for video in videos {
            let path = join(self.path, video);
            let info = parse_anime_filename(video);
            let covers = if is_loose {
                shared.code = self.code_in([path_stem(video)]);
                Covers {
                    named: find_own_cover(dirs, &path),
                    other: None,
                }
            } else {
                covers.find(dirs, &path, self.root, !info.episode_label.is_empty())
            };
            let still = find_local_episode_still(dirs, &path);
            let mut item = self.item(&shared, video, path, info);
            item.cover_local = covers.named;
            item.other_cover = covers.other;
            item.episode_still.clone_from(&still);
            item.episode_still_local = still;
            emit(item)?;
        }
        ControlFlow::Continue(())
    }

    fn item(&self, shared: &Shared, video: &str, path: String, info: AnimeNameInfo) -> UpsertItem {
        let nfo = shared.local.nfo.as_ref();
        let local_metadata = py_json_dumps(&self.metadata_json(shared, &info));
        let audio_tracks = shared.audio.tracks_for(video);
        let audio_tracks = py_json_dumps(&Value::array(audio_tracks.iter().map(track_json)));
        let mut item = UpsertItem {
            path,
            code: shared.code.code.clone(),
            folder_levels: Some(self.levels.to_owned()),
            media_root: self.library.media_root.clone(),
            local_metadata: Some(Some(local_metadata)),
            external_audio_tracks: Some(Some(audio_tracks)),
            content_role: Some("main".to_owned()),
            special_parent_levels: self.special_parent_levels.clone(),
            release_date: nfo.and_then(|nfo| nfo.premiered.clone()),
            duration: nfo.and_then(|nfo| nfo.runtime).filter(|m| *m != 0),
            created_at: shared.created_at.clone(),
            ..UpsertItem::default()
        };
        if self.special_parent_levels.is_some() {
            let stem = path_stem(video).to_owned();
            item.content_role = Some("special".to_owned());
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
        item: &mut UpsertItem,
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
        if !info.episode_label.is_empty() {
            let episode = info.episode.map(i64::from);
            item.episode_number = episode;
            item.tmdb_type = Some("tv".to_owned());
            item.tmdb_episode = episode;
            let season = season_from_folder(self.name).or(info.season);
            item.tmdb_season = Some(season.unwrap_or(1));
            // The number columns cannot hold 12.5, so the title has to tell it.
            item.episode_title = episode.is_none().then_some(info.episode_label);
        }
    }

    /// The code in the folder's name, else the first one among its files.
    fn folder_code(&self, listing: &Listing) -> FolderCode {
        let files = listing
            .entries()
            .iter()
            .filter(|entry| entry.kind != EntryKind::Dir)
            .map(|entry| path_stem(&entry.name));
        self.code_in(std::iter::once(self.name).chain(files))
    }

    fn code_in<'n>(&self, names: impl IntoIterator<Item = &'n str>) -> FolderCode {
        let mut codes = names
            .into_iter()
            .filter_map(|name| release_code(self.library, name));
        codes.next().unwrap_or_else(|| FolderCode {
            code: generate_folder_identifier(self.name),
            is_release_code: false,
            is_explicit: false,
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
        if self.library.uses_javdatabase() {
            fields.push(("jav_code_explicit", Value::Bool(shared.code.is_explicit)));
        }
        Value::object(fields)
    }
}

pub(crate) fn release_code(library: &Library, name: &str) -> Option<FolderCode> {
    let strict = library.uses_javdatabase();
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
