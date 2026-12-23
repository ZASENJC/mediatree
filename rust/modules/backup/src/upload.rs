use std::path::Path;
use std::sync::Arc;

use axum::extract::multipart::{Field, MultipartRejection};
use axum::extract::{Multipart, State};
use axum::http::{header, HeaderMap};
use axum::response::Response;
use sdk::web::{blocking, Failure};
use tokio::io::AsyncWriteExt as _;

use crate::refusal::Refusal;
use crate::restore::{succeeded, Source};
use crate::staging::Staging;
use crate::{space, Backup};

/// `POST /api/restore/upload`。
pub async fn restore(
    State(module): State<Arc<Backup>>,
    headers: HeaderMap,
    form: Result<Multipart, MultipartRejection>,
) -> Result<Response, Failure> {
    let mut form = form.map_err(|_| Refusal::new(400, "No file uploaded"))?;
    let received = receive(&module, &headers, &mut form).await;
    if received.is_err() {
        // 不读完请求体就回答，对方可能只看到连接被断开，看不到原因。
        while let Ok(Some(mut field)) = form.next_field().await {
            while let Ok(Some(_)) = field.chunk().await {}
        }
    }
    let (source, staging) = received?;
    let restored = module.restore(source, Some(staging)).await?;
    Ok(succeeded("Backup restored successfully", restored).await)
}

async fn receive(
    module: &Backup,
    headers: &HeaderMap,
    form: &mut Multipart,
) -> Result<(Source, Staging), Refusal> {
    let missing = || Refusal::new(400, "No file uploaded");
    let mut field = loop {
        let field = form.next_field().await.map_err(|_| missing())?;
        let field = field.ok_or_else(missing)?;
        if field.name() == Some("file") {
            break field;
        }
    };
    let name = field.file_name().filter(|name| !name.is_empty());
    let name = name.ok_or_else(missing)?;
    // 与 Python 相同，区分大小写。
    let extension = match Path::new(name).extension().and_then(|text| text.to_str()) {
        Some("db") => "db",
        Some("gz") => "gz",
        _ => {
            let message = "Invalid file type, expected .db or .tar.gz";
            return Err(Refusal::new(400, message));
        }
    };

    let announced = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|length| length.to_str().ok()?.parse().ok())
        .unwrap_or(0);
    let data = module.paths.data.clone();
    let (staging, budget) = blocking(move || {
        space::ensure(&data, announced, "接收备份")?;
        let staging = Staging::create(&data);
        let budget = space::budget(&data);
        staging
            .and_then(|staging| Ok((staging, budget?)))
            .map_err(|error| Refusal::io("恢复", &error))
    })
    .await?;
    let path = staging.upload(extension);
    save(&mut field, &path, budget).await?;
    let source = match extension {
        "db" => Source::Database(path),
        _ => Source::Archive(path),
    };
    Ok((source, staging))
}

async fn save(field: &mut Field<'_>, path: &Path, budget: u64) -> Result<(), Refusal> {
    let failed = |error| Refusal::io("恢复", &error);
    let mut file = tokio::fs::File::create(path).await.map_err(failed)?;
    let mut received = 0;
    loop {
        let chunk = field.chunk().await.map_err(|error| {
            tracing::warn!(%error, "an upload was cut short");
            Refusal::new(400, "上传中断，原数据未改动")
        })?;
        let Some(chunk) = chunk else { break };
        received += chunk.len() as u64;
        if received > budget {
            return Err(Refusal::new(507, "磁盘剩余空间不足，无法接收备份"));
        }
        file.write_all(&chunk).await.map_err(failed)?;
    }
    file.flush().await.map_err(failed)
}
