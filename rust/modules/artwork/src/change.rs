use std::path::Path as FilePath;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{FromRequest as _, Multipart, Path, Request, State};
use axum::http::{header, StatusCode};
use axum::response::Response;
use contracts::error::ValidationError;
use mt_store::queries::artwork::is_registered_image;
use mt_store::queries::metadata::{folder_movie_count, FolderReach};
use sdk::web::{self, path_int, Failure, JsonObject};
use sdk::{CommandName, DatabaseError, StorageError};
use serde_json::{json, Value};
use storage_api::args::{SetFolderBackdrop, SetFolderCover, SetMovieCover};

use crate::download::FetchError;
use crate::files::Shelf;
use crate::keys;
use crate::picture::Recipe;
use crate::Artwork;

type Module = State<Arc<Artwork>>;

/// 上传的图片最大多少字节，本地图片同样受限。
pub const MAX_UPLOAD: usize = 32 * 1024 * 1024;

/// 为什么没有换成。
#[derive(Debug)]
pub enum ChangeError {
    /// 目录里没有可以更新的影片。
    NoTarget,
    /// 选中的本地图片不能用。
    Local(&'static str),
    Fetch(FetchError),
    Storage(StorageError),
    Database(DatabaseError),
}

impl std::fmt::Display for ChangeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoTarget => formatter.write_str("这个文件夹里没有可以更换图片的影片"),
            Self::Local(reason) => formatter.write_str(reason),
            Self::Fetch(error) => error.fmt(formatter),
            Self::Storage(error) => error.fmt(formatter),
            Self::Database(error) => error.fmt(formatter),
        }
    }
}

impl From<FetchError> for ChangeError {
    fn from(error: FetchError) -> Self {
        Self::Fetch(error)
    }
}

impl From<StorageError> for ChangeError {
    fn from(error: StorageError) -> Self {
        Self::Storage(error)
    }
}

impl From<DatabaseError> for ChangeError {
    fn from(error: DatabaseError) -> Self {
        Self::Database(error)
    }
}

impl From<ChangeError> for Failure {
    fn from(error: ChangeError) -> Self {
        match error {
            ChangeError::NoTarget => Failure::text(404, error.to_string()),
            ChangeError::Storage(error) => error.into(),
            ChangeError::Database(error) => error.into(),
            ChangeError::Fetch(FetchError::Store(reason)) => {
                tracing::error!(reason, "图片保存失败");
                Failure::Internal
            }
            error => Failure::text(400, error.to_string()),
        }
    }
}

/// 用户选的图片存盘后的结果。
struct Chosen {
    key: String,
    /// 本地图片没有来源地址。
    remote: Option<String>,
}

/// `POST /api/movies/{movie_id}/cover`：JSON `{url}`，或 multipart 的 `file`。
pub async fn movie_cover(
    State(module): Module,
    Path(movie_id): Path<String>,
    request: Request,
) -> Result<Response, Failure> {
    let movie_id = path_int("movie_id", &movie_id)?;
    let selection = Selection::read(request).await?;
    let movie = module.movie(movie_id).await?;
    let movie = movie.ok_or_else(|| Failure::text(404, "Not Found"))?;
    match selection {
        Selection::None => Err(Failure::text(400, "No cover source provided")),
        Selection::Upload(raw) => {
            let key = keys::digest(&raw);
            module.keep(&key, raw, Recipe::UPLOAD).await?;
            module.set_movie_cover(movie_id, &key, None).await?;
            Ok(web::json(&json!({ "ok": true, "cover_local": key })))
        }
        Selection::Url(url) => {
            let Chosen { key, remote } = module.choose_cover(&movie.media_root, &url).await?;
            module
                .set_movie_cover(movie_id, &key, remote.clone())
                .await?;
            let answer = json!({ "ok": true, "cover_local": key, "cover_remote": remote });
            Ok(web::json(&answer))
        }
    }
}

/// `POST /api/folder/cover`
pub async fn folder_cover(State(module): Module, body: JsonObject) -> Result<Response, Failure> {
    let (folder, url) = (text(&body, "folder"), text(&body, "url"));
    if folder.is_empty() || url.is_empty() {
        return Err(Failure::text(400, "folder and url required"));
    }
    let library = module.library(&body).await?;
    module.change_folder_cover(&library, &folder, &url).await?;
    Ok(web::json(&json!({ "ok": true })))
}

/// `POST /api/folder/backdrop`
pub async fn folder_backdrop(State(module): Module, body: JsonObject) -> Result<Response, Failure> {
    let (folder, url) = (text(&body, "folder"), text(&body, "url"));
    if folder.is_empty() {
        return Err(Failure::text(400, "folder required"));
    }
    let library = module.library(&body).await?;
    if url.is_empty() {
        return Err(Failure::text(400, "No URL provided"));
    }
    module.change_backdrop(library, folder, url).await?;
    Ok(web::json(&json!({ "ok": true })))
}

impl Artwork {
    async fn library(&self, body: &JsonObject) -> Result<String, Failure> {
        let requested = text(body, "media_root");
        sdk::enabled_library(&self.platform, &self.database, &requested).await
    }

    /// 换掉目录下全部普通影片的封面，返回影片数与缓存键。
    pub async fn change_folder_cover(
        &self,
        library: &str,
        folder: &str,
        url: &str,
    ) -> Result<(u64, String), ChangeError> {
        self.require_target(library, folder).await?;
        let Chosen { key, remote } = self.choose_cover(library, url).await?;
        let args = SetFolderCover {
            media_root: library.to_owned(),
            folder_levels: folder.to_owned(),
            cover_remote: remote.unwrap_or_default(),
            cover_local: key.clone(),
        };
        let updated = self
            .update(CommandName::ArtworkSetFolderCover, args)
            .await?;
        Ok((updated, key))
    }

    async fn change_backdrop(
        &self,
        library: String,
        folder: String,
        url: String,
    ) -> Result<(), ChangeError> {
        self.require_target(&library, &folder).await?;
        // 远程背景图由浏览器直接加载，只存地址；本地图片浏览器取不到，要先放进缓存。
        let fanart_local = if is_local(&url) {
            let raw = self.registered_image(&library, &url).await?;
            let key = keys::backdrop(&raw);
            self.keep(&key, raw, Recipe::UPLOAD).await?;
            key
        } else {
            url
        };
        let args = SetFolderBackdrop {
            media_root: library,
            folder_levels: folder,
            fanart_local,
        };
        self.update(CommandName::ArtworkSetFolderBackdrop, args)
            .await?;
        Ok(())
    }

    /// 没有可更新的影片时不下载，也就不会留下无人引用的文件。
    async fn require_target(&self, library: &str, folder: &str) -> Result<(), ChangeError> {
        let (library, folder) = (library.to_owned(), folder.to_owned());
        let query = move |store: &mt_store::ReadOnlyStore| {
            let connection = store.connection();
            folder_movie_count(connection, &library, &folder, FolderReach::Subtree)
        };
        match self.database.read(query).await? {
            0 => Err(ChangeError::NoTarget),
            _ => Ok(()),
        }
    }

    async fn choose_cover(&self, library: &str, url: &str) -> Result<Chosen, ChangeError> {
        if is_local(url) {
            let raw = self.registered_image(library, url).await?;
            let key = keys::digest(&raw);
            self.keep(&key, raw, Recipe::COVER).await?;
            return Ok(Chosen { key, remote: None });
        }
        let key = keys::chosen(url);
        self.downloads.store(Shelf::Covers, &key, url).await?;
        let remote = Some(url.to_owned());
        Ok(Chosen { key, remote })
    }

    /// 读取媒体库里的图片：数据库里登记过，并且真实位置在这个库的目录内。
    async fn registered_image(&self, library: &str, path: &str) -> Result<Bytes, ChangeError> {
        let (root, wanted) = (library.to_owned(), path.to_owned());
        let query = move |store: &mt_store::ReadOnlyStore| {
            is_registered_image(store.connection(), &root, &wanted)
        };
        if !self.database.read(query).await? {
            return Err(ChangeError::Local("只能选择这个媒体库里已登记的图片"));
        }
        let (root, path) = (library.to_owned(), path.to_owned());
        let read = web::blocking(move || {
            let root = mt_fs::Root::new(root).ok()?;
            let file = root.resolve_path(FilePath::new(&path)).ok()?;
            mt_fs::read_capped(&file, MAX_UPLOAD).ok()
        });
        let raw = read.await;
        let raw = raw.ok_or(ChangeError::Local("这张本地图片读不了，或者超过 32 MB"))?;
        Ok(raw.into())
    }

    async fn keep(&self, key: &str, raw: Bytes, recipe: Recipe) -> Result<(), ChangeError> {
        let (files, wanted) = (self.files.clone(), key.to_owned());
        if web::blocking(move || files.claim(Shelf::Covers, &wanted)).await {
            return Ok(());
        }
        let jpeg = self.renderer.jpeg(raw, recipe).await;
        let jpeg = jpeg.map_err(|error| FetchError::Picture(error.to_string()))?;
        let (files, key) = (self.files.clone(), key.to_owned());
        let saved = web::blocking(move || files.save(Shelf::Covers, &key, &jpeg)).await;
        Ok(saved.map_err(|error| FetchError::Store(error.to_string()))?)
    }

    async fn set_movie_cover(
        &self,
        movie_id: i64,
        key: &str,
        cover_remote: Option<String>,
    ) -> Result<(), Failure> {
        let args = SetMovieCover {
            movie_id,
            cover_local: key.to_owned(),
            cover_remote,
        };
        match self.update(CommandName::ArtworkSetMovieCover, args).await {
            // 影片在下载期间被删除。
            Err(ChangeError::Storage(error)) if error.code() == "not_found" => {
                Err(Failure::text(404, "Not Found"))
            }
            outcome => Ok(outcome.map(drop)?),
        }
    }

    /// 返回更新的影片数。
    async fn update(
        &self,
        command: CommandName,
        args: impl serde::Serialize,
    ) -> Result<u64, ChangeError> {
        let storage = self.platform.storage();
        let answer = storage.command(command.as_str(), args).await?;
        Ok(answer.result["updated"].as_u64().unwrap_or(0))
    }
}

/// 换单片封面的请求体。
enum Selection {
    None,
    Url(String),
    Upload(Bytes),
}

impl Selection {
    async fn read(request: Request) -> Result<Self, Failure> {
        let content_type = request.headers().get(header::CONTENT_TYPE);
        let content_type = content_type.and_then(|value| value.to_str().ok());
        if content_type.is_some_and(|kind| kind.starts_with("multipart/form-data")) {
            return Self::read_form(request).await;
        }
        let headers = request.headers().clone();
        let raw = Bytes::from_request(request, &()).await;
        let raw = raw.map_err(|error| unreadable(error.status(), error.body_text()))?;
        if raw.is_empty() {
            return Ok(Self::None);
        }
        let url = text(&JsonObject::read(&headers, &raw)?, "url");
        Ok(if url.is_empty() {
            Self::None
        } else {
            Self::Url(url)
        })
    }

    async fn read_form(request: Request) -> Result<Self, Failure> {
        let form = Multipart::from_request(request, &()).await;
        let mut form = form.map_err(|error| unreadable(error.status(), error.body_text()))?;
        let mut selection = Self::None;
        loop {
            let field = form.next_field().await;
            let field = field.map_err(|error| unreadable(error.status(), error.body_text()))?;
            let Some(field) = field else {
                return Ok(selection);
            };
            let name = field.name().unwrap_or_default().to_owned();
            let uploaded = field.file_name().is_some_and(|name| !name.is_empty());
            let raw = field.bytes().await;
            let raw = raw.map_err(|error| unreadable(error.status(), error.body_text()))?;
            match name.as_str() {
                "file" if uploaded => selection = Self::Upload(raw),
                // FastAPI 把表单里的 `data` 当成 dict 校验，任何文本都不通过。
                "data" => return Err(not_a_dictionary(&raw)),
                _ => {}
            }
        }
    }
}

fn not_a_dictionary(raw: &[u8]) -> Failure {
    Failure::validation(vec![ValidationError {
        kind: "dict_type".to_owned(),
        loc: vec!["body".to_owned(), "data".to_owned()],
        msg: "Input should be a valid dictionary".to_owned(),
        input: Value::from(String::from_utf8_lossy(raw)),
    }])
}

fn unreadable(status: StatusCode, reason: String) -> Failure {
    if status == StatusCode::PAYLOAD_TOO_LARGE {
        return Failure::text(413, "图片不能超过 32 MB");
    }
    Failure::text(status.as_u16(), reason)
}

/// 本地图片用绝对路径表示，其余都按网址处理。
fn is_local(url: &str) -> bool {
    url.starts_with('/')
}

fn text(body: &JsonObject, key: &str) -> String {
    let given = body.truthy(key).and_then(|_| body.string(key));
    given.unwrap_or_default()
}
