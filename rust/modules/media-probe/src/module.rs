use std::path::{Path as FilePath, PathBuf};
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::response::Response;
use axum::routing::get;
use mt_localmeta::{find_external_audio_tracks, AudioTrack, DirCache, DiskFs};
use mt_proc::Pool;
use mt_store::queries::playback::{playback_source, PlaybackSource};
use sdk::web::{self, path_int, Failure};
use sdk::{Database, Module, ModuleManifest, ModuleRoutes, Platform, Routes};
use serde::Serialize;
use serde_json::Value;

use crate::cache::{Key, ProbeCache};
use crate::probe::{self, Probe};

pub struct MediaProbe {
    manifest: ModuleManifest,
    database: Database,
    media_root: PathBuf,
    pool: Pool,
    cache: ProbeCache,
}

impl MediaProbe {
    /// # Errors
    ///
    /// 数据库无法打开。
    pub fn new(platform: Platform) -> Result<Self, String> {
        let manifest = ModuleManifest::from_json(include_str!("../module.json"))
            .map_err(|error| error.to_string())?;
        let context = platform.context();
        let database = Database::open(context, &manifest).map_err(|error| error.to_string())?;
        let media_root = context.media_root.clone();
        Ok(Self {
            manifest,
            database,
            media_root: media_root.unwrap_or_else(|| PathBuf::from("/media")),
            pool: Pool::probe(),
            cache: ProbeCache::default(),
        })
    }

    async fn source(&self, movie_id: &str) -> Result<PlaybackSource, Failure> {
        let movie_id = path_int("movie_id", movie_id)?;
        self.database
            .read(move |store| playback_source(store.connection(), movie_id))
            .await?
            .ok_or_else(not_found)
    }

    /// 文件的探测结果。外层 `None` 表示文件不存在或不在媒体目录内，内层表示探测失败。
    async fn probe(&self, path: &str) -> Option<Option<Arc<Probe>>> {
        let (root, file) = (self.media_root.clone(), path.to_owned());
        let key = web::blocking(move || locate(&root, file)).await?;
        let probed = self.cache.get(key, probe::run(&self.pool, path)).await;
        Some(probed)
    }
}

impl Module for MediaProbe {
    fn manifest(&self) -> &ModuleManifest {
        &self.manifest
    }

    fn routes(self: Arc<Self>) -> ModuleRoutes {
        Routes::new(&self.manifest, Arc::clone(&self))
            .add("media_probe.media_info", media_info)
            .internal("/internal/media-probe/movies/{movie_id}", get(probe_movie))
            .finish()
    }
}

fn not_found() -> Failure {
    Failure::text(404, "Not Found")
}

fn locate(media_root: &FilePath, path: String) -> Option<Key> {
    let open = || {
        let file = mt_fs::Root::new(media_root)?.open_library_file(&std::path::absolute(&path)?)?;
        let metadata = file.metadata()?;
        Ok::<_, mt_fs::PathError>((metadata.modified()?, metadata.len()))
    };
    match open() {
        Ok((modified, size)) => Some(Key {
            path,
            modified,
            size,
        }),
        Err(error) => {
            tracing::warn!("无法打开媒体文件: {path}: {error}");
            None
        }
    }
}

async fn probe_movie(
    State(module): State<Arc<MediaProbe>>,
    Path(movie_id): Path<String>,
) -> Result<Response, Failure> {
    let source = module.source(&movie_id).await?;
    match module.probe(&source.path).await {
        Some(probe) => Ok(web::json(&*probe.unwrap_or_default())),
        None => Err(not_found()),
    }
}

#[derive(Serialize)]
#[serde(untagged)]
enum MediaInfo {
    Found {
        duration: f64,
        video_codec: String,
        audio_codec: String,
        audio_channels: i64,
        container: String,
        external_audio_tracks: Vec<Value>,
    },
    /// 文件不存在时 Python 只返回这几个键，时长是整数 0。
    Missing {
        duration: u8,
        video_codec: &'static str,
        audio_codec: &'static str,
        external_audio_tracks: Vec<Value>,
    },
}

async fn media_info(
    State(module): State<Arc<MediaProbe>>,
    Path(movie_id): Path<String>,
) -> Result<Response, Failure> {
    let source = module.source(&movie_id).await?;
    let probe = module.probe(&source.path).await;
    let external_audio_tracks = match source.external_audio_tracks {
        stored if !stored.is_empty() => stored.iter().map(web::to_json).collect(),
        // 影片文件缺失时 Python 也会在目录里找。
        _ => {
            let (root, path) = (module.media_root.clone(), source.path.clone());
            web::blocking(move || external_audio(&root, &path)).await
        }
    };
    let Some(probe) = probe else {
        return Ok(web::json(&MediaInfo::Missing {
            duration: 0,
            video_codec: "",
            audio_codec: "",
            external_audio_tracks,
        }));
    };
    let probe = probe.unwrap_or_default();
    let codec = |kind| {
        let stream = probe.first(kind);
        stream
            .and_then(|s| s.codec_name.clone())
            .unwrap_or_default()
    };
    let container = mt_naming::py::lower_suffix(&source.path);
    Ok(web::json(&MediaInfo::Found {
        duration: probe.duration,
        video_codec: codec("video"),
        audio_codec: codec("audio"),
        audio_channels: probe.first("audio").map_or(0, |stream| stream.channels),
        container: container.trim_start_matches('.').to_owned(),
        external_audio_tracks,
    }))
}

/// 扫描时没有登记外挂音轨的影片，播放时再找一次。
fn external_audio(media_root: &FilePath, video: &str) -> Vec<Value> {
    let inside = || {
        let (root, path) = (mt_fs::Root::new(media_root)?, std::path::absolute(video)?);
        // 媒体目录本身可以是链接，数据库里的路径两种写法都有。
        Ok::<_, mt_fs::PathError>(path.starts_with(media_root) || path.starts_with(root.as_path()))
    };
    if !inside().unwrap_or(false) {
        return Vec::new();
    }
    find_external_audio_tracks(&mut DirCache::new(&DiskFs), video)
        .iter()
        .map(track_json)
        .collect()
}

fn track_json(track: &AudioTrack) -> Value {
    serde_json::json!({
        "path": track.path,
        "name": track.name,
        "source": "external",
        "language": track.language,
        "codec": track.codec,
        "format": track.codec,
        "title": track.title,
        "is_external": true,
    })
}
