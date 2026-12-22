use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::header::{ACCESS_CONTROL_ALLOW_ORIGIN, CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, Request};
use axum::response::{IntoResponse as _, Response};
use axum::routing::get;
use mt_fs::{PathError, Root};
use mt_store::queries::subtitles::subtitle_source;
use sdk::web::{self, guess_type, path_int, percent_encode, Failure, OpenFile};
use sdk::{Database, Module, ModuleManifest, ModuleRoutes, Platform, Routes};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::convert::{Converted, Converter, Problem, MAX_SUBTITLE};
use crate::external::{ExternalCache, ExternalSubtitle};
use crate::font_routes;
use crate::fonts::Fonts;

/// 外挂字幕的轨道号从这里开始，之前的是内嵌字幕。
const FIRST_EXTERNAL: i64 = 1000;
const ANY_ORIGIN: HeaderValue = HeaderValue::from_static("*");
/// ffprobe 自己最多 15 秒，另留排队的时间。
const PROBE_PATIENCE: Duration = Duration::from_secs(30);
const MAX_PROBE: usize = 4 * 1024 * 1024;

pub struct Subtitles {
    manifest: ModuleManifest,
    platform: Platform,
    database: Database,
    media_root: PathBuf,
    external: ExternalCache,
    converter: Converter,
    pub(crate) fonts: Fonts,
}

/// `media.probe@1` 的答复中用到的部分。
#[derive(Deserialize)]
struct Probe {
    streams: Vec<Stream>,
}

#[derive(Deserialize)]
struct Stream {
    index: i64,
    codec_type: String,
    codec_name: Option<String>,
    language: Option<String>,
    title: Option<String>,
}

impl Subtitles {
    /// # Errors
    ///
    /// 数据库无法打开，或没有配置数据目录。
    pub fn new(platform: Platform) -> Result<Self, String> {
        let manifest = ModuleManifest::from_json(include_str!("../module.json"))
            .map_err(|error| error.to_string())?;
        let context = platform.context();
        let database = Database::open(context, &manifest).map_err(|error| error.to_string())?;
        let media_root = context.media_root.clone();
        let data_dir = context.data_dir.clone().ok_or("MT_DATA_DIR is not set")?;
        Ok(Self {
            manifest,
            platform,
            database,
            media_root: media_root.unwrap_or_else(|| PathBuf::from("/media")),
            external: ExternalCache::default(),
            converter: Converter::new(),
            fonts: Fonts::new(&data_dir),
        })
    }

    async fn video(&self, movie_id: i64) -> Result<String, Failure> {
        let source = self
            .database
            .read(move |store| subtitle_source(store.connection(), movie_id))
            .await?;
        Ok(source.ok_or_else(not_found)?.path)
    }

    async fn external(self: &Arc<Self>, video: &str) -> Arc<Vec<ExternalSubtitle>> {
        let (module, video) = (Arc::clone(self), video.to_owned());
        web::blocking(move || module.external.find(&module.media_root, &video)).await
    }

    async fn external_track(self: &Arc<Self>, video: &str, track: i64) -> Option<ExternalSubtitle> {
        let index = usize::try_from(track.checked_sub(FIRST_EXTERNAL)?).ok()?;
        self.external(video).await.get(index).cloned()
    }

    /// 内嵌字幕及其轨道号，即它在 ffprobe 流列表中的位置。
    /// 探测模块不可用时没有内嵌字幕，外挂字幕照常可用。
    async fn embedded(&self, movie_id: i64) -> Vec<(i64, Stream)> {
        let streams = match self.probe(movie_id).await {
            Ok(probe) => probe.streams,
            Err(error) => {
                tracing::warn!("没有取得影片 {movie_id} 的内嵌字幕: {error}");
                Vec::new()
            }
        };
        (0..)
            .zip(streams)
            .filter(|(_, stream)| stream.codec_type == "subtitle")
            .collect()
    }

    async fn probe(&self, movie_id: i64) -> Result<Probe, String> {
        let path = format!("/internal/media-probe/movies/{movie_id}");
        let request = Request::get(path).body(Body::empty());
        let request = request.map_err(|error| error.to_string())?;
        let answer = async {
            let capabilities = self.platform.capabilities();
            let response = capabilities.call("media.probe@1", request).await;
            let response = response.map_err(|error| error.to_string())?;
            let status = response.status();
            if !status.is_success() {
                return Err(format!("status {status}"));
            }
            let body = axum::body::to_bytes(response.into_body(), MAX_PROBE).await;
            let body = body.map_err(|error| error.to_string())?;
            serde_json::from_slice(&body).map_err(|error| error.to_string())
        };
        let answer = tokio::time::timeout(PROBE_PATIENCE, answer).await;
        answer.map_err(|_| "timed out".to_owned())?
    }

    async fn load(self: &Arc<Self>, movie_id: i64, track: i64) -> Result<Converted, Failure> {
        let video = self.video(movie_id).await?;
        let converted = if track >= FIRST_EXTERNAL {
            let subtitle = self.external_track(&video, track).await;
            let subtitle = subtitle.ok_or_else(not_found)?;
            self.converter.external(&self.media_root, &subtitle).await
        } else {
            let mut streams = self.embedded(movie_id).await.into_iter();
            let stream = streams.find(|(index, _)| *index == track);
            let (_, stream) = stream.ok_or_else(not_found)?;
            let codec = stream.codec_name.unwrap_or_default();
            let converter = &self.converter;
            converter
                .embedded(&self.media_root, &video, stream.index, &codec)
                .await
        };
        converted.map_err(|problem| match problem {
            Problem::Unreadable => not_found(),
            Problem::TooLarge => {
                let limit = MAX_SUBTITLE / 1024 / 1024;
                let detail = format!("字幕超过 {limit} MB，无法在网页中显示，请用外部播放器观看");
                Failure::text(413, detail)
            }
            Problem::Busy => Failure::text(503, "正在处理的字幕过多，请稍后再试"),
        })
    }
}

impl Module for Subtitles {
    fn manifest(&self) -> &ModuleManifest {
        &self.manifest
    }

    fn routes(self: Arc<Self>) -> ModuleRoutes {
        let limit = DefaultBodyLimit::max(font_routes::MAX_FONT);
        Routes::new(&self.manifest, Arc::clone(&self))
            .add("subtitles.tracks", tracks)
            .add("subtitles.subtitle", subtitle)
            .add("subtitles.subtitle_content", subtitle_content)
            .add("subtitles.subtitle_file", subtitle_file)
            .add("subtitles.fonts.list", font_routes::list)
            .add("subtitles.fonts.default.head", font_routes::serve_default)
            .add("subtitles.fonts.default.get", font_routes::serve_default)
            .add_with("subtitles.fonts.upload", font_routes::upload, |route| {
                route.layer(limit)
            })
            .add("subtitles.fonts.delete", font_routes::delete)
            .add("subtitles.fonts.serve.head", font_routes::serve)
            .add("subtitles.fonts.serve.get", font_routes::serve)
            .internal(
                "/internal/subtitles/movies/{movie_id}/external",
                get(external_names),
            )
            .finish()
    }
}

pub(crate) fn not_found() -> Failure {
    Failure::text(404, "Not Found")
}

/// 两个编号都有误时，FastAPI 一并列出。
fn track_ids(movie_id: &str, track: &str) -> Result<(i64, i64), Failure> {
    let track = path_int("track_index", track);
    match (path_int("movie_id", movie_id), track) {
        (Ok(movie_id), Ok(track)) => Ok((movie_id, track)),
        (Err(Failure::Validation(mut errors)), Err(Failure::Validation(more))) => {
            errors.extend(more);
            Err(Failure::Validation(errors))
        }
        (Err(failure), _) | (_, Err(failure)) => Err(failure),
    }
}

/// 字段顺序与 Python 相同，内嵌与外挂不一样。
#[derive(Serialize)]
#[serde(untagged)]
enum Track {
    Embedded {
        index: i64,
        stream_index: i64,
        codec: String,
        language: String,
        title: String,
        format: String,
        url: String,
        source: &'static str,
        is_external: bool,
        web_supported: bool,
    },
    External {
        index: i64,
        stream_index: i64,
        codec: String,
        language: &'static str,
        title: String,
        name: String,
        source: &'static str,
        format: String,
        url: String,
        is_external: bool,
        web_supported: bool,
    },
}

impl Track {
    fn embedded(movie_id: i64, index: i64, stream: Stream) -> Self {
        const WEB: [&str; 7] = ["ass", "ssa", "srt", "subrip", "webvtt", "vtt", "mov_text"];
        let codec = stream.codec_name.filter(|codec| !codec.is_empty());
        let codec = codec.unwrap_or_else(|| "unknown".to_owned());
        let title = stream.title.or_else(|| stream.language.clone());
        Self::Embedded {
            index,
            stream_index: stream.index,
            language: stream.language.unwrap_or_else(|| "und".to_owned()),
            title: title.unwrap_or_default(),
            format: codec.clone(),
            url: format!("/api/subtitle/{movie_id}/{index}"),
            source: "embedded",
            is_external: false,
            web_supported: WEB.contains(&codec.to_lowercase().as_str()),
            codec,
        }
    }

    fn external(movie_id: i64, index: i64, subtitle: &ExternalSubtitle) -> Self {
        Self::External {
            index,
            stream_index: -1,
            codec: subtitle.format.clone(),
            language: subtitle.language,
            title: subtitle.name.clone(),
            name: subtitle.name.clone(),
            source: "external",
            format: subtitle.format.clone(),
            url: format!("/api/subtitle/{movie_id}/{index}"),
            is_external: true,
            web_supported: subtitle.web_supported(),
        }
    }
}

async fn tracks(
    State(module): State<Arc<Subtitles>>,
    Path(movie_id): Path<String>,
) -> Result<Response, Failure> {
    let movie_id = path_int("movie_id", &movie_id)?;
    let video = module.video(movie_id).await?;
    let (embedded, external) = tokio::join!(module.embedded(movie_id), module.external(&video));
    let embedded = embedded.into_iter();
    let embedded = embedded.map(|(index, stream)| Track::embedded(movie_id, index, stream));
    let external = (FIRST_EXTERNAL..).zip(external.iter());
    let external = external.map(|(index, subtitle)| Track::external(movie_id, index, subtitle));
    Ok(web::json(&embedded.chain(external).collect::<Vec<_>>()))
}

async fn subtitle(
    State(module): State<Arc<Subtitles>>,
    Path((movie_id, track)): Path<(String, String)>,
) -> Result<Response, Failure> {
    let (movie_id, track) = track_ids(&movie_id, &track)?;
    let converted = module.load(movie_id, track).await?;
    let mut response = respond(converted);
    let headers = response.headers_mut();
    headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, ANY_ORIGIN);
    Ok(response)
}

/// 与 Python 一致：内容同上，但内嵌字幕不允许跨域读取。
async fn subtitle_content(
    State(module): State<Arc<Subtitles>>,
    Path((movie_id, track)): Path<(String, String)>,
) -> Result<Response, Failure> {
    let (movie_id, track) = track_ids(&movie_id, &track)?;
    let mut response = respond(module.load(movie_id, track).await?);
    if track >= FIRST_EXTERNAL {
        let headers = response.headers_mut();
        headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, ANY_ORIGIN);
    }
    Ok(response)
}

fn respond(converted: Converted) -> Response {
    let headers = [(CONTENT_TYPE, converted.content_type)];
    (headers, Body::from(converted.text)).into_response()
}

/// 外挂字幕的原始文件，供外部播放器下载。地址里的文件名不参与查找。
async fn subtitle_file(
    State(module): State<Arc<Subtitles>>,
    Path((movie_id, track, _filename)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let (movie_id, track) = track_ids(&movie_id, &track)?;
    let video = module.video(movie_id).await?;
    let subtitle = module.external_track(&video, track).await;
    let ExternalSubtitle { path, name, .. } = subtitle.ok_or_else(not_found)?;
    let root = module.media_root.clone();
    let open = move || {
        let file = Root::new(root)?.open_library_file(&std::path::absolute(path)?)?;
        Ok::<_, PathError>(OpenFile::new(file)?)
    };
    let file = web::blocking(open).await.map_err(|error| {
        tracing::warn!("无法打开字幕 {name}: {error}");
        not_found()
    })?;
    let mut extra = HeaderMap::new();
    extra.insert(ACCESS_CONTROL_ALLOW_ORIGIN, ANY_ORIGIN);
    extra.insert(CONTENT_DISPOSITION, attachment(&name)?);
    let content_type = HeaderValue::from_static(guess_type(&name));
    Ok(file.respond_cacheable(&headers, content_type, extra))
}

fn attachment(name: &str) -> Result<HeaderValue, Failure> {
    let encoded = percent_encode(name);
    let disposition = if encoded == name {
        format!("attachment; filename=\"{name}\"")
    } else {
        format!("attachment; filename*=utf-8''{encoded}")
    };
    HeaderValue::from_str(&disposition).map_err(|_| Failure::internal())
}

/// `subtitles.external@1`：外挂字幕的轨道号与文件名，供播放列表使用。
async fn external_names(
    State(module): State<Arc<Subtitles>>,
    Path(movie_id): Path<String>,
) -> Result<Response, Failure> {
    let video = module.video(path_int("movie_id", &movie_id)?).await?;
    let external = module.external(&video).await;
    let names = (FIRST_EXTERNAL..).zip(external.iter());
    let names = names.map(|(index, subtitle)| json!({ "index": index, "name": subtitle.name }));
    Ok(web::json(&names.collect::<Vec<_>>()))
}
