use std::sync::Arc;

use axum::body::Body;
use axum::extract::State;
use axum::http::header;
use axum::response::{IntoResponse, Response};
use sdk::web::{self, blocking, Failure, Params};
use tokio_util::io::ReaderStream;

use crate::refusal::Refusal;
use crate::{archive, snapshot, Backup};

pub async fn create(
    State(module): State<Arc<Backup>>,
    params: Params,
) -> Result<Response, Failure> {
    if !module.paths.database.exists() {
        return Err(Failure::text(404, "Database not found"));
    }
    if params.string("backup_type", "core") == "full" {
        full(&module).await
    } else {
        core(&module).await
    }
}

/// 与 Python 相同，下载的同时在 `data/backups/` 留一份。
async fn core(module: &Backup) -> Result<Response, Failure> {
    let failed = |error| Refusal::io("备份", &error);
    let snapshot = module.snapshot().await?;
    let path = blocking(move || snapshot.publish("mediatree_backup", &snapshot::stamp()))
        .await
        .map_err(failed)?;
    let file = tokio::fs::File::open(&path).await.map_err(failed)?;
    let length = file.metadata().await.map_err(failed)?.len();
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let headers = [
        (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
        (header::CONTENT_LENGTH, length.to_string()),
        (
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{name}\""),
        ),
    ];
    Ok((headers, Body::from_stream(ReaderStream::new(file))).into_response())
}

async fn full(module: &Backup) -> Result<Response, Failure> {
    // Python 读取封面目录时会顺手创建它，所以归档里总有 `covers/`。
    std::fs::create_dir_all(module.paths.data.join("covers"))
        .map_err(|error| Refusal::io("备份", &error))?;
    let snapshot = module.snapshot().await?;
    let name = format!("mediatree_full_{}.tar.gz", snapshot::stamp());
    let archive = archive::stream(snapshot, module.paths.data.clone());
    let mut response = web::stream("application/gzip", archive);
    let disposition = format!("attachment; filename={name}");
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        disposition.parse().expect("an ASCII file name"),
    );
    Ok(response)
}
