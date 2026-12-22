use std::sync::Arc;

use axum::extract::multipart::{Field, MultipartError, MultipartRejection};
use axum::extract::rejection::PathRejection;
use axum::extract::{Multipart, Path, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use bytes::{Bytes, BytesMut};
use sdk::web::{self, Failure, OpenFile};
use serde_json::json;
use tokio::sync::mpsc;

use crate::family::is_font;
use crate::fonts;
use crate::module::{not_found, Subtitles};

/// 单个文件的中日韩字体集约 100 MB。
pub(crate) const MAX_FONT: usize = 128 * 1024 * 1024;
/// 文件系统只允许 255 字节。
const MAX_NAME: usize = 200;

pub(crate) async fn list(State(module): State<Arc<Subtitles>>) -> Response {
    let fonts = web::blocking(move || module.fonts.list()).await;
    web::json(&json!({ "fonts": fonts }))
}

pub(crate) async fn serve_default(
    State(module): State<Arc<Subtitles>>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let font = web::blocking(move || module.fonts.open_default()).await;
    respond(font, &headers)
}

pub(crate) async fn serve(
    State(module): State<Arc<Subtitles>>,
    name: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let Path(name) = name.map_err(|_| not_found())?;
    let font = web::blocking(move || module.fonts.open(&name)).await;
    respond(font, &headers)
}

fn respond(
    font: Option<(std::fs::File, &'static str)>,
    headers: &HeaderMap,
) -> Result<Response, Failure> {
    let (file, content_type) = font.ok_or_else(not_found)?;
    let file = OpenFile::new(file).map_err(|_| not_found())?;
    let cache = HeaderValue::from_static("public, max-age=86400");
    let extra = HeaderMap::from_iter([(CACHE_CONTROL, cache)]);
    Ok(file.respond_cacheable(headers, HeaderValue::from_static(content_type), extra))
}

pub(crate) async fn delete(
    State(module): State<Arc<Subtitles>>,
    name: Result<Path<String>, PathRejection>,
) -> Result<Response, Failure> {
    let Path(name) = name.map_err(|_| not_found())?;
    match web::blocking(move || module.fonts.remove(&name)).await {
        Ok(true) => Ok(web::json(&json!({ "ok": true }))),
        Ok(false) => Err(not_found()),
        Err(error) => {
            tracing::error!("无法删除字体: {error}");
            Err(Failure::internal())
        }
    }
}

pub(crate) async fn upload(
    State(module): State<Arc<Subtitles>>,
    form: Result<Multipart, MultipartRejection>,
) -> Result<Response, Failure> {
    let mut form = form.map_err(|_| missing_file())?;
    let field = loop {
        let field = form.next_field().await.map_err(bad_form)?;
        let field = field.ok_or_else(missing_file)?;
        if field.name() == Some("file") && field.file_name().is_some() {
            break field;
        }
    };
    let name = clean_name(field.file_name().unwrap_or_default())?;
    save(&module, name, field).await
}

/// 边收边写，不在内存里攒整个文件。连接中断或超过上限时不留下残缺的字体。
async fn save(
    module: &Arc<Subtitles>,
    name: String,
    mut field: Field<'_>,
) -> Result<Response, Failure> {
    let mut head = BytesMut::new();
    while head.len() < 4 {
        match field.chunk().await.map_err(bad_form)? {
            Some(chunk) => head.extend_from_slice(&chunk),
            None => break,
        }
    }
    if !is_font(&head) {
        return Err(Failure::text(400, "文件内容不是有效的字体"));
    }
    let (sender, receiver) = mpsc::channel::<Option<Bytes>>(4);
    let receive = async move {
        let mut chunk = Some(head.freeze());
        loop {
            let last = chunk.is_none();
            // 写入端已经出错时不必再收，由它报告原因。
            if sender.send(chunk).await.is_err() || last {
                return Ok(());
            }
            chunk = field.chunk().await?;
        }
    };
    let write = {
        let (module, name) = (Arc::clone(module), name.clone());
        web::blocking(move || module.fonts.save(&name, receiver))
    };
    let (received, written) = tokio::join!(receive, write);
    received.map_err(bad_form)?;
    let family = written.map_err(|error| {
        tracing::error!("无法保存字体 {name}: {error}");
        Failure::text(500, "字体保存失败，请检查数据目录的剩余空间和写入权限")
    })?;
    let saved = json!({ "ok": true, "name": name, "family": family });
    Ok(web::json(&saved))
}

/// 上传时的原始文件名，去掉路径（DIFF-016）。
fn clean_name(raw: &str) -> Result<String, Failure> {
    let name = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    let name: String = name.chars().filter(|c| !c.is_control()).collect();
    let name = name.trim();
    if fonts::content_type(name).is_none() {
        let detail = "Only font files allowed (.ttf, .otf, .ttc, .woff, .woff2)";
        return Err(Failure::text(400, detail));
    }
    if name.len() > MAX_NAME {
        return Err(Failure::text(400, "字体文件名过长"));
    }
    Ok(name.to_owned())
}

/// FastAPI 对缺少必填字段 `file` 的答复。
fn missing_file() -> Failure {
    let mut failure = Failure::missing_body();
    if let Failure::Validation(errors) = &mut failure {
        errors[0].loc.push("file".to_owned());
    }
    failure
}

fn bad_form(error: MultipartError) -> Failure {
    if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
        let detail = format!("字体文件不能超过 {} MB", MAX_FONT / 1024 / 1024);
        return Failure::text(413, detail);
    }
    tracing::debug!("上传的表单不完整: {error}");
    Failure::text(400, "Invalid multipart data.")
}

#[cfg(test)]
mod tests {
    use super::*;

    // DIFF-112
    #[test]
    fn names_keep_only_the_last_component() {
        for (raw, expected) in [
            ("思源 黑体.ttf", "思源 黑体.ttf"),
            ("../../etc/a.OTF", "a.OTF"),
            ("C:\\Fonts\\a.ttc", "a.ttc"),
            (" a\u{0}\n.woff2 ", "a.woff2"),
        ] {
            assert_eq!(clean_name(raw).unwrap(), expected);
        }
        let long = format!("{}.ttf", "字".repeat(80));
        for raw in ["", ".ttf", "a.ttf/", "a.jpg", "a.ttf.exe", "..", &long] {
            assert_eq!(clean_name(raw).unwrap_err().status(), 400, "{raw}");
        }
    }
}
