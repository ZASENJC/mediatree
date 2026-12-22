use std::fs::File;
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::time::SystemTime;

use axum::body::Body;
use axum::http::header::{
    ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, ETAG, IF_RANGE, LAST_MODIFIED,
    RANGE,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use bytes::Bytes;
use futures_util::{stream, Stream};
use sdk::web;

use crate::range::ByteRange;

/// 每个下载只占用这么多内存；下一块等客户端收走上一块才读。
const CHUNK: u64 = 256 * 1024;

/// 已打开的文件。大小取自打开的句柄，之后被替换也不会前后不一。
pub(crate) struct OpenFile {
    pub(crate) file: File,
    pub(crate) size: u64,
    modified: SystemTime,
}

impl OpenFile {
    pub(crate) fn new(file: File) -> io::Result<Self> {
        let metadata = file.metadata()?;
        Ok(Self {
            size: metadata.len(),
            modified: metadata.modified()?,
            file,
        })
    }

    /// 200 或 206，带 `Content-Length` 与 `Content-Range`；其余响应头由调用者补充。
    pub(crate) fn respond(self, range: ByteRange, content_type: HeaderValue) -> Response {
        let (status, start, length) = match range {
            ByteRange::Whole => (StatusCode::OK, 0, self.size),
            ByteRange::Part { start, end } => (StatusCode::PARTIAL_CONTENT, start, end - start + 1),
            ByteRange::Unsatisfiable => return unsatisfiable(self.size),
        };
        let size = self.size;
        let mut response = Response::new(Body::from_stream(read(self.file, start, length)));
        *response.status_mut() = status;
        let headers = response.headers_mut();
        headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        headers.insert(CONTENT_LENGTH, length.into());
        headers.insert(CONTENT_TYPE, content_type);
        if let ByteRange::Part { start, end } = range {
            headers.insert(CONTENT_RANGE, text(&format!("bytes {start}-{end}/{size}")));
        }
        response
    }

    /// 与 Starlette 的 `FileResponse` 相同：另带校验头，并识别 `If-Range`。
    pub(crate) fn respond_cacheable(self, request: &HeaderMap, content_type: &str) -> Response {
        let since_epoch = self.modified.duration_since(SystemTime::UNIX_EPOCH);
        let modified = since_epoch.unwrap_or_default().as_nanos();
        let etag = text(&format!("\"{modified:x}-{:x}\"", self.size));
        let last_modified = text(&httpdate::fmt_http_date(self.modified));
        let unchanged = request
            .get(IF_RANGE)
            .is_none_or(|seen| *seen == etag || *seen == last_modified);
        let range = if unchanged {
            self.requested_range(request)
        } else {
            ByteRange::Whole
        };
        let mut response = self.respond(range, text(content_type));
        if response.status().is_success() {
            let headers = response.headers_mut();
            headers.insert(ETAG, etag);
            headers.insert(LAST_MODIFIED, last_modified);
        }
        response
    }

    pub(crate) fn requested_range(&self, request: &HeaderMap) -> ByteRange {
        // 含非 ASCII 字节的请求头同样不合规范。
        let header = request.get(RANGE).and_then(|value| value.to_str().ok());
        ByteRange::parse(header, self.size)
    }
}

fn unsatisfiable(size: u64) -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
    let headers = response.headers_mut();
    headers.insert(CONTENT_RANGE, text(&format!("bytes */{size}")));
    response
}

/// 由数字、日期和固定文字组成的响应头。
fn text(value: &str) -> HeaderValue {
    HeaderValue::from_str(value).expect("the header is ASCII")
}

/// 文件的一段。文件中途变短时提前结束，`Content-Length` 对不上，连接会被中断。
fn read(file: File, start: u64, length: u64) -> impl Stream<Item = io::Result<Bytes>> {
    stream::try_unfold((file, start, length), |(file, start, left)| async move {
        if left == 0 {
            return Ok(None);
        }
        let (file, chunk) = web::blocking(move || read_chunk(file, start, left)).await?;
        let read = chunk.len() as u64;
        let next = (file, start + read, left - read);
        Ok((read > 0).then(|| (Bytes::from(chunk), next)))
    })
}

fn read_chunk(mut file: File, start: u64, left: u64) -> io::Result<(File, Vec<u8>)> {
    let size = left.min(CHUNK);
    let mut chunk = Vec::with_capacity(size as usize);
    file.seek(SeekFrom::Start(start))?;
    (&mut file).take(size).read_to_end(&mut chunk)?;
    Ok((file, chunk))
}

/// Python `mimetypes` 对媒体目录中常见文件的判断；不认识的一律按下载处理。
pub(crate) fn guess_type(path: &str) -> &'static str {
    match mt_naming::py::lower_suffix(path).as_str() {
        ".jpg" | ".jpeg" | ".jpe" => "image/jpeg",
        ".png" => "image/png",
        ".webp" => "image/webp",
        ".gif" => "image/gif",
        ".avif" => "image/avif",
        ".bmp" => "image/bmp",
        ".heic" => "image/heic",
        ".heif" => "image/heif",
        ".tif" | ".tiff" => "image/tiff",
        ".ico" => "image/vnd.microsoft.icon",
        ".mp4" => "video/mp4",
        ".webm" => "video/webm",
        ".mov" | ".qt" => "video/quicktime",
        ".mpg" | ".mpeg" | ".mpe" | ".mpa" | ".m1v" => "video/mpeg",
        ".avi" => "video/x-msvideo",
        ".mp3" | ".mp2" => "audio/mpeg",
        ".aac" | ".adts" | ".ass" => "audio/aac",
        ".opus" => "audio/opus",
        ".wav" => "audio/x-wav",
        ".srt" | ".txt" => "text/plain; charset=utf-8",
        ".vtt" => "text/vtt; charset=utf-8",
        _ => "application/octet-stream",
    }
}
