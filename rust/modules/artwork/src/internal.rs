//! 供其他模块调用的 `artwork.fetch@1` 与 `artwork.serve@1`，约定见 metadata 的 README。

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use sdk::web;
use serde::Deserialize;
use serde_json::json;

use crate::change::ChangeError;
use crate::download::FetchError;
use crate::files::Shelf;
use crate::{keys, Artwork};

#[derive(Deserialize)]
struct Fetch {
    kind: Kind,
    url: String,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Cover,
    Still,
}

#[derive(Deserialize)]
struct FolderCover {
    media_root: String,
    folder_levels: String,
    url: String,
}

/// `POST /internal/artwork/fetch`
pub async fn fetch(State(module): State<Arc<Artwork>>, body: Bytes) -> Response {
    let Ok(Fetch { kind, url }) = serde_json::from_slice(&body) else {
        return invalid();
    };
    let shelf = match kind {
        Kind::Cover => Shelf::Covers,
        Kind::Still => Shelf::Stills,
    };
    let key = keys::digest(&url);
    match module.downloads.store(shelf, &key, &url).await {
        Ok(()) => {
            let path = module.files.path(shelf, &key);
            web::json(&json!({ "key": key, "path": path.to_string_lossy() }))
        }
        Err(error) => refuse(&ChangeError::Fetch(error)),
    }
}

/// `POST /internal/artwork/folder-cover`
pub async fn folder_cover(State(module): State<Arc<Artwork>>, body: Bytes) -> Response {
    let Ok(wanted) = serde_json::from_slice::<FolderCover>(&body) else {
        return invalid();
    };
    let changed = module
        .change_folder_cover(&wanted.media_root, &wanted.folder_levels, &wanted.url)
        .await;
    match changed {
        Ok((updated, key)) => web::json(&json!({ "updated": updated, "cover_local": key })),
        Err(error) => refuse(&error),
    }
}

fn invalid() -> Response {
    error(StatusCode::BAD_REQUEST, "invalid_arguments", "请求参数无效")
}

fn refuse(reason: &ChangeError) -> Response {
    let (status, code) = match reason {
        ChangeError::NoTarget => (StatusCode::NOT_FOUND, "no_target"),
        ChangeError::Local(_) => (StatusCode::FORBIDDEN, "url_not_allowed"),
        ChangeError::Fetch(FetchError::Refused(_)) => (StatusCode::FORBIDDEN, "url_not_allowed"),
        ChangeError::Fetch(FetchError::Download(_)) => (StatusCode::BAD_GATEWAY, "download_failed"),
        ChangeError::Fetch(FetchError::Picture(_)) => {
            (StatusCode::UNSUPPORTED_MEDIA_TYPE, "not_an_image")
        }
        ChangeError::Fetch(FetchError::Store(_)) | ChangeError::Database(_) => {
            (StatusCode::INTERNAL_SERVER_ERROR, "store_failed")
        }
        ChangeError::Storage(error) => (StatusCode::SERVICE_UNAVAILABLE, error.code()),
    };
    error(status, code, &reason.to_string())
}

fn error(status: StatusCode, code: &str, detail: &str) -> Response {
    web::status_json(status, &json!({ "detail": detail, "code": code }))
}
