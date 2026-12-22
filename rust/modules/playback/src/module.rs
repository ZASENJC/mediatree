use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::http::header::{
    ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_ORIGIN, ACCESS_CONTROL_EXPOSE_HEADERS,
    CONTENT_DISPOSITION, CONTENT_TYPE,
};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode};
use axum::response::{IntoResponse as _, Response};
use mt_fs::{PathError, Root};
use mt_proc::Pool;
use mt_store::queries::subtitles::{subtitle_source, SubtitleSource};
use sdk::web::{self, guess_type, path_int, Failure, OpenFile, Params};
use sdk::{Database, Module, ModuleManifest, ModuleRoutes, Platform, Routes};
use serde::de::DeserializeOwned;
use serde::Deserialize;

use crate::playlist::{self, ExternalSubtitle};
use crate::transcode::Transcode;

/// 其他模块迟迟不答时放弃，缺时长或字幕也能播放。
const PATIENCE: Duration = Duration::from_secs(15);
const CORS: [(HeaderName, &str); 3] = [
    (ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
    (ACCESS_CONTROL_ALLOW_HEADERS, "Range, Content-Type"),
    (
        ACCESS_CONTROL_EXPOSE_HEADERS,
        "Content-Range, Accept-Ranges, Content-Length",
    ),
];
const MAX_ANSWER: usize = 4 * 1024 * 1024;

pub struct Playback {
    manifest: ModuleManifest,
    platform: Platform,
    database: Database,
    media_root: PathBuf,
    transcodes: Pool,
}

impl Playback {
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
            platform,
            database,
            media_root: media_root.unwrap_or_else(|| PathBuf::from("/media")),
            transcodes: Pool::transcode(),
        })
    }

    /// 转码中的 ffmpeg 数量。
    #[must_use]
    pub fn active_transcodes(&self) -> usize {
        self.transcodes.active()
    }

    async fn movie(&self, movie_id: i64) -> Result<SubtitleSource, Failure> {
        self.database
            .read(move |store| subtitle_source(store.connection(), movie_id))
            .await?
            .ok_or_else(not_found)
    }

    /// 向可选依赖取数据；对方不可用、超时或答复异常时记日志并返回 `None`。
    async fn ask<T: DeserializeOwned>(&self, capability: &str, path: String) -> Option<T> {
        let request = Request::get(path).body(Body::empty()).ok()?;
        let capabilities = self.platform.capabilities().clone();
        let answer = async {
            let response = capabilities
                .call(capability, request)
                .await
                .map_err(|error| error.to_string())?;
            let status = response.status();
            if !status.is_success() {
                return Err(format!("status {status}"));
            }
            let body = axum::body::to_bytes(response.into_body(), MAX_ANSWER).await;
            let body = body.map_err(|error| error.to_string())?;
            serde_json::from_slice(&body).map_err(|error| error.to_string())
        };
        match tokio::time::timeout(PATIENCE, answer).await {
            Ok(Ok(answer)) => Some(answer),
            Ok(Err(error)) => {
                tracing::warn!("{capability} 没有给出结果: {error}");
                None
            }
            Err(_) => {
                tracing::warn!("{capability} 在 {PATIENCE:?} 内没有答复");
                None
            }
        }
    }

    async fn duration(&self, movie_id: i64) -> f64 {
        #[derive(Deserialize)]
        struct Probe {
            duration: f64,
        }
        let path = format!("/internal/media-probe/movies/{movie_id}");
        let probe: Option<Probe> = self.ask("media.probe@1", path).await;
        probe.map_or(0.0, |probe| probe.duration)
    }

    async fn open(
        &self,
        open: impl FnOnce(&Root) -> Result<std::fs::File, PathError> + Send + 'static,
    ) -> Result<OpenFile, PathError> {
        let root = self.media_root.clone();
        web::blocking(move || Ok(OpenFile::new(open(&Root::new(root)?)?)?)).await
    }
}

impl Module for Playback {
    fn manifest(&self) -> &ModuleManifest {
        &self.manifest
    }

    fn routes(self: Arc<Self>) -> ModuleRoutes {
        Routes::new(&self.manifest, Arc::clone(&self))
            .add("playback.media_file", media_file)
            .add("playback.stream", stream)
            .add("playback.external_playlist", external_playlist)
            .finish()
    }
}

fn not_found() -> Failure {
    Failure::text(404, "Not Found")
}

async fn media_file(
    State(module): State<Arc<Playback>>,
    path: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let Path(path) = path.map_err(|_| not_found())?;
    let content_type = HeaderValue::from_static(guess_type(&path));
    let open = move |root: &Root| Ok(root.resolve_existing(&path)?.open()?);
    let file = module.open(open).await.map_err(|error| {
        tracing::debug!("媒体目录中没有可读取的文件: {error}");
        not_found()
    })?;
    Ok(file.respond_cacheable(&headers, content_type, HeaderMap::new()))
}

async fn stream(
    State(module): State<Arc<Playback>>,
    method: Method,
    Path(movie_id): Path<String>,
    query: Params,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let movie_id = path_int("movie_id", &movie_id)?;
    let path = module.movie(movie_id).await?.path;
    let open = {
        let path = path.clone();
        move |root: &Root| root.open_library_file(&std::path::absolute(path)?)
    };
    let file = match module.open(open).await {
        Ok(file) => file,
        Err(error) => {
            tracing::warn!("无法打开影片文件: {path}: {error}");
            return Ok(missing_file());
        }
    };
    if let Some(transcode) = Transcode::from_query(&query) {
        // DIFF-097：HEAD 只要响应头，不启动 ffmpeg。
        if method == Method::HEAD {
            return Ok(transcode.respond(None, module.duration(movie_id).await));
        }
        // 同时进行，探测慢也不推迟转码开始。
        let command = transcode.command(&path);
        let (running, duration) = tokio::join!(
            module.transcodes.stream(&command),
            module.duration(movie_id)
        );
        let running = running.map_err(|error| {
            tracing::error!("无法启动 ffmpeg: {error}");
            Failure::internal()
        })?;
        return Ok(transcode.respond(Some(running), duration));
    }
    let range = file.requested_range(&headers);
    let mut response = file.respond(range, HeaderValue::from_static(video_type(&path)));
    // 与 Python 一致：416 没有 CORS 头，后两个只在 206 出现。
    let cors: &[_] = match response.status() {
        StatusCode::PARTIAL_CONTENT => &CORS,
        StatusCode::OK => &CORS[..1],
        _ => &[],
    };
    for (name, value) in cors {
        let value = HeaderValue::from_static(value);
        response.headers_mut().insert(name.clone(), value);
    }
    Ok(response)
}

/// Python 的裸 `Response`，没有 `Content-Type`。
fn missing_file() -> Response {
    let mut response = Response::new(Body::from("File not found"));
    *response.status_mut() = StatusCode::NOT_FOUND;
    response
}

async fn external_playlist(
    State(module): State<Arc<Playback>>,
    Path(filename): Path<String>,
    query: Params,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let movie_id = filename.strip_suffix(".m3u").ok_or_else(not_found)?;
    let movie_id = path_int("movie_id", movie_id)?;
    let movie = module.movie(movie_id).await?;
    let path = format!("/internal/subtitles/movies/{movie_id}/external");
    let subtitles: Option<Vec<ExternalSubtitle>> = module.ask("subtitles.external@1", path).await;
    let title = [&movie.title, &movie.code]
        .into_iter()
        .find(|text| !text.is_empty())
        .map_or_else(|| mt_naming::py::path_name(&movie.path), String::as_str);
    let playlist = playlist::render(
        &playlist::base_url(&headers),
        movie_id,
        title,
        query.raw("token"),
        &subtitles.unwrap_or_default(),
    );
    let disposition = format!("attachment; filename=\"mediatree-{movie_id}.m3u\"");
    let headers = [
        (CONTENT_TYPE, "audio/x-mpegurl"),
        (CONTENT_DISPOSITION, &disposition),
    ];
    Ok((headers, playlist).into_response())
}

fn video_type(path: &str) -> &'static str {
    match mt_naming::py::lower_suffix(path).as_str() {
        ".mkv" => "video/x-matroska",
        ".webm" => "video/webm",
        ".avi" | ".divx" => "video/x-msvideo",
        ".mov" => "video/quicktime",
        ".wmv" => "video/x-ms-wmv",
        ".flv" => "video/x-flv",
        ".ts" => "video/mp2t",
        ".mpg" | ".mpeg" => "video/mpeg",
        ".ogv" | ".ogm" => "video/ogg",
        ".rmvb" | ".rm" => "application/vnd.rn-realmedia",
        ".asf" => "video/x-ms-asf",
        ".3gp" => "video/3gpp",
        ".3g2" => "video/3gpp2",
        _ => "video/mp4",
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn video_types_match_the_golden() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../fixtures/golden/playback_subtitles/constants.json"
        );
        let golden: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        for (suffix, content_type) in golden["stream"]["MIME_MAP"].as_object().unwrap() {
            for path in [
                format!("/media/a{suffix}"),
                format!("a.x{}", suffix.to_uppercase()),
            ] {
                assert_eq!(super::video_type(&path), content_type, "{path}");
            }
        }
        for path in ["a.m2ts", "a", ".mkv"] {
            assert_eq!(super::video_type(path), "video/mp4", "{path}");
        }
    }
}
