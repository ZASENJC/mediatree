use std::fs::File;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderValue};
use axum::response::{IntoResponse as _, Response};
use mt_localmeta::{find_local_episode_still, DirCache, DiskFs};
use mt_net::Image;
use mt_store::queries::artwork::ArtworkSource;
use sdk::web::{self, guess_type, path_int, Failure, OpenFile};
use serde_json::json;

use crate::download::Fetched;
use crate::files::Shelf;
use crate::{keys, Artwork};

type Module = State<Arc<Artwork>>;

const JPEG: &str = "image/jpeg";

/// `GET /api/cover/{movie_id}`：缓存、本地图片、远程图片、视频画面，依次尝试。
///
/// 地址不随封面变化，所以都不允许浏览器缓存。
pub async fn cover(
    State(module): Module,
    Path(movie_id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let movie = module.existing(&movie_id).await?;
    if let Some(cover) = movie.cover_local.clone() {
        let files = module.files.clone();
        let key = cover.clone();
        if let Some(file) = web::blocking(move || files.open(Shelf::Covers, &key)).await {
            return respond(file, JPEG, &headers, no_store()).await;
        }
        if let Some(url) = &movie.cover_remote {
            let site = site_headers();
            let restored = module.restore(Shelf::Covers, &cover, url, &site);
            if let Some(image) = restored.await {
                return image.respond(&headers, no_store()).await;
            }
        }
        if let Some(file) = module.local(&cover).await {
            return respond(file, guess_type(&cover), &headers, no_store()).await;
        }
    }
    if let Some(url) = &movie.cover_remote {
        if let Some(image) = module.proxy(url, &site_headers()).await {
            return remote(image, no_store());
        }
    }
    if let Some(file) = module.stills.cover(&movie).await {
        return respond(file, JPEG, &headers, no_store()).await;
    }
    Ok((axum::http::StatusCode::NOT_FOUND, "No cover available").into_response())
}

/// `GET /api/cached-cover/{cache_key}`：公开接口。
pub async fn cached_cover(
    State(module): Module,
    Path(cache_key): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let files = module.files.clone();
    let file = web::blocking(move || files.open(Shelf::Covers, &cache_key)).await;
    respond(file.ok_or_else(missing)?, JPEG, &headers, HeaderMap::new()).await
}

/// `GET /api/continue-cover/{movie_id}`
pub async fn continue_cover(
    State(module): Module,
    Path(movie_id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let movie = module.existing(&movie_id).await?;
    let file = if uses_snapshot(&movie) {
        module.stills.open_snapshot(&movie).await
    } else {
        None
    };
    respond(file.ok_or_else(missing)?, JPEG, &headers, no_store()).await
}

/// `POST /api/continue-cover-reset/{movie_id}`
pub async fn reset_continue_cover(
    State(module): Module,
    Path(movie_id): Path<String>,
) -> Result<Response, Failure> {
    let movie_id = path_int("movie_id", &movie_id)?;
    module.snapshots.forget(movie_id);
    if let Some(movie) = module.movie(movie_id).await?.filter(uses_snapshot) {
        module.stills.remove_snapshot(&movie).await;
    }
    Ok(web::json(&json!({ "ok": true })))
}

/// `GET /api/episode-still/{movie_id}`
pub async fn episode_still(
    State(module): Module,
    Path(movie_id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let movie = module.existing(&movie_id).await?;
    let stored = [&movie.episode_still_local, &movie.episode_still];
    for path in stored.into_iter().flatten().filter(|path| !is_url(path)) {
        if let Some(file) = module.local(path).await {
            return respond(file, guess_type(path), &headers, HeaderMap::new()).await;
        }
    }
    if let Some(url) = movie.episode_still.as_deref().filter(|url| is_url(url)) {
        // 剧照登记的是完整路径，封面登记的是键。
        let still = movie.episode_still_local.as_deref().and_then(keys::stored);
        if let Some(still) = still {
            if let Some(image) = module.restore(Shelf::Stills, still, url, &[]).await {
                return image.respond(&headers, HeaderMap::new()).await;
            }
        }
        if let Some(image) = module.proxy(url, &[]).await {
            return remote(image, HeaderMap::new());
        }
    }
    if let Some((path, file)) = beside_video(&movie).await {
        return respond(file, guess_type(&path), &headers, HeaderMap::new()).await;
    }
    let file = module.stills.episode(&movie).await;
    respond(file.ok_or_else(missing)?, JPEG, &headers, HeaderMap::new()).await
}

/// `GET /api/thumbnail/{movie_id}/{index}`
pub async fn thumbnail(
    State(module): Module,
    Path((movie_id, index)): Path<(String, String)>,
) -> Result<Response, Failure> {
    let index = path_int("index", &index);
    let movie = module.existing(&movie_id).await?;
    let index = usize::try_from(index?).map_err(|_| missing())?;
    let url = movie.thumbnails.get(index).ok_or_else(missing)?;
    let image = module.proxy(url, &site_headers()).await;
    remote(image.ok_or_else(missing)?, HeaderMap::new())
}

impl Artwork {
    async fn existing(&self, movie_id: &str) -> Result<ArtworkSource, Failure> {
        let movie = self.movie(path_int("movie_id", movie_id)?).await?;
        movie.ok_or_else(missing)
    }

    async fn local(&self, path: &str) -> Option<File> {
        let media_root = sdk::libraries::media_root(&self.platform);
        let (files, path) = (self.files.clone(), path.to_owned());
        web::blocking(move || files.open_local(&path, media_root.as_ref())).await
    }

    /// 数据库里登记过、文件却丢失的图片（例如只恢复了数据库）：重新下载，存回原来的位置。
    ///
    /// 只在键正是由这个网址算出来时才做，否则存回的文件与登记的对不上。
    async fn restore(
        &self,
        shelf: Shelf,
        key: &str,
        url: &str,
        headers: &[(String, String)],
    ) -> Option<Restored> {
        if key != keys::digest(url) && key != keys::chosen(url) {
            return None;
        }
        match self.downloads.restore(shelf, key, url, headers).await {
            Ok(Fetched::Saved) => {
                let (files, key) = (self.files.clone(), key.to_owned());
                let file = web::blocking(move || files.open(shelf, &key)).await;
                file.map(Restored::File)
            }
            Ok(Fetched::Unsaved { jpeg, reason }) => {
                tracing::warn!(reason, "重新下载的图片没能存盘");
                Some(Restored::Unsaved(jpeg))
            }
            Err(error) => {
                tracing::debug!(%error, "没能重新下载丢失的图片");
                None
            }
        }
    }

    async fn proxy(&self, url: &str, headers: &[(String, String)]) -> Option<Image> {
        let image = self.downloads.proxy(url, headers).await;
        image
            .inspect_err(|error| tracing::debug!(%error, "取不到远程图片"))
            .ok()
    }
}

/// 重新下载的图片。
enum Restored {
    File(File),
    Unsaved(Bytes),
}

impl Restored {
    async fn respond(self, request: &HeaderMap, extra: HeaderMap) -> Result<Response, Failure> {
        match self {
            Self::File(file) => respond(file, JPEG, request, extra).await,
            Self::Unsaved(jpeg) => {
                let headers = [(header::CONTENT_TYPE, HeaderValue::from_static(JPEG))];
                Ok((extra, headers, jpeg).into_response())
            }
        }
    }
}

/// `should_use_continue_snapshot`：特殊集和剧集不用，剧集有自己的单集剧照。
pub fn uses_snapshot(movie: &ArtworkSource) -> bool {
    movie.content_role != "special"
        && movie.tmdb_type.as_deref() != Some("tv")
        && movie.tmdb_episode.is_none()
        && movie.episode_number.is_none()
}

async fn beside_video(movie: &ArtworkSource) -> Option<(String, File)> {
    let (media_root, video) = (movie.media_root.clone(), movie.path.clone());
    web::blocking(move || {
        let path = find_local_episode_still(&mut DirCache::new(&DiskFs), &video)?;
        let root = mt_fs::Root::new(media_root).ok()?;
        let file = root.open_library_file(path.as_ref()).ok()?;
        Some((path, file))
    })
    .await
}

fn is_url(text: &str) -> bool {
    text.starts_with("http://") || text.starts_with("https://")
}

/// Javdatabase 的图片要求来源是它自己的页面。
fn site_headers() -> [(String, String); 2] {
    [
        ("Referer", "https://www.javdatabase.com"),
        ("User-Agent", "Mozilla/5.0"),
    ]
    .map(|(name, value)| (name.to_owned(), value.to_owned()))
}

fn no_store() -> HeaderMap {
    HeaderMap::from_iter([(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))])
}

fn missing() -> Failure {
    Failure::text(404, "Not Found")
}

async fn respond(
    file: File,
    content_type: &'static str,
    request: &HeaderMap,
    extra: HeaderMap,
) -> Result<Response, Failure> {
    let file = web::blocking(move || OpenFile::new(file)).await;
    let file = file.map_err(|error| {
        tracing::warn!(%error, "图片文件读不了");
        missing()
    })?;
    let content_type = HeaderValue::from_static(content_type);
    Ok(file.respond_cacheable(request, content_type, extra))
}

fn remote(image: Image, extra: HeaderMap) -> Result<Response, Failure> {
    let content_type = HeaderValue::from_str(&image.content_type).map_err(|_| missing())?;
    let headers = [(header::CONTENT_TYPE, content_type)];
    Ok((extra, headers, image.bytes).into_response())
}
