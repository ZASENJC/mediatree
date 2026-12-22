use std::fs::File;
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
use std::time::{Duration, SystemTime};

use axum::body::{Body, Bytes};
use axum::http::header::{
    ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, ETAG, IF_RANGE, LAST_MODIFIED,
    RANGE,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use futures_util::{stream, Stream};
use md5::{Digest as _, Md5};
use mt_store::pyjson::write_float;

use super::range::ByteRange;

/// 每个下载只占用这么多内存；下一块等客户端收走上一块才读。
const CHUNK: u64 = 256 * 1024;

/// 9999-12-31T23:59:59Z，HTTP 日期能表示的最晚时间。
const LAST_HTTP_DATE: u64 = 253_402_300_799;

/// 准备发给客户端的文件。
///
/// 大小、校验头与内容都取自同一个句柄，路径上的文件之后被替换也不会前后不一。
/// 只接受已打开的文件：用 `mt_fs::Root` 打开，路径才会留在允许的目录内。
#[derive(Debug)]
pub struct OpenFile {
    file: File,
    size: u64,
    /// 秒与纳秒。损坏的文件系统会给出 1970 年以前的时间。
    modified: (i64, i64),
}

impl OpenFile {
    /// `file` 不能是 `try_clone` 得到的副本：副本之间共用读取位置，同时读取会串内容。
    ///
    /// # Errors
    ///
    /// 读不到文件信息，或者不是普通文件。
    pub fn new(file: File) -> io::Result<Self> {
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            let error = "not a regular file";
            return Err(io::Error::new(io::ErrorKind::InvalidInput, error));
        }
        Ok(Self {
            size: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            file,
        })
    }

    /// 200、206 或 416，不带校验头。除 416 外都有 `Accept-Ranges` 与 `Content-Length`。
    #[must_use]
    pub fn respond(self, range: ByteRange, content_type: HeaderValue) -> Response {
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

    /// 对应 Starlette 的 `FileResponse(path, headers=extra)`：带 `ETag` 与 `Last-Modified`，
    /// 识别 `Range` 与 `If-Range`。
    ///
    /// `Cache-Control`、`Content-Disposition` 等由调用者放进 `extra`，416 不带它们。
    #[must_use]
    pub fn respond_cacheable(
        self,
        request: &HeaderMap,
        content_type: HeaderValue,
        extra: HeaderMap,
    ) -> Response {
        let (etag, last_modified) = (self.etag(), self.last_modified());
        let unchanged = request
            .get(IF_RANGE)
            .is_none_or(|seen| *seen == etag || *seen == last_modified);
        let range = if unchanged {
            self.requested_range(request)
        } else {
            ByteRange::Whole
        };
        let mut response = self.respond(range, content_type);
        if response.status().is_success() {
            let headers = response.headers_mut();
            headers.insert(ETAG, etag);
            headers.insert(LAST_MODIFIED, last_modified);
            headers.extend(extra);
        }
        response
    }

    /// 请求头 `Range` 对这个文件的含义，不看 `If-Range`。
    #[must_use]
    pub fn requested_range(&self, request: &HeaderMap) -> ByteRange {
        // 含非 ASCII 字节的请求头同样不合规范。
        let header = request.get(RANGE).and_then(|value| value.to_str().ok());
        ByteRange::parse(header, self.size)
    }

    /// 与 Starlette 相同，升级后浏览器已有的缓存仍然有效：
    /// `md5(str(st_mtime) + "-" + str(st_size))`，`st_mtime` 是浮点数。
    fn etag(&self) -> HeaderValue {
        let (seconds, nanoseconds) = self.modified;
        let mut version = String::new();
        write_float(&mut version, seconds as f64 + 1e-9 * nanoseconds as f64);
        version.push_str(&format!("-{}", self.size));
        text(&format!("\"{:x}\"", Md5::digest(version)))
    }

    fn last_modified(&self) -> HeaderValue {
        let seconds = u64::try_from(self.modified.0).unwrap_or(0);
        let seconds = Duration::from_secs(seconds.min(LAST_HTTP_DATE));
        text(&httpdate::fmt_http_date(SystemTime::UNIX_EPOCH + seconds))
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

/// 文件的一段。读取出错时连接中断，客户端不会把残缺的内容当成完整的。
fn read(file: File, start: u64, length: u64) -> impl Stream<Item = io::Result<Bytes>> {
    stream::try_unfold((file, start, length), |(file, start, left)| async move {
        if left == 0 {
            return Ok(None);
        }
        let read = super::blocking(move || read_chunk(file, start, left)).await;
        let (file, chunk) = read.inspect_err(|error| tracing::warn!("文件没有发送完: {error}"))?;
        let read = chunk.len() as u64;
        Ok(Some((
            Bytes::from(chunk),
            (file, start + read, left - read),
        )))
    })
}

fn read_chunk(mut file: File, start: u64, left: u64) -> io::Result<(File, Vec<u8>)> {
    let size = left.min(CHUNK);
    let mut chunk = Vec::with_capacity(size as usize);
    file.seek(SeekFrom::Start(start))?;
    (&mut file).take(size).read_to_end(&mut chunk)?;
    if (chunk.len() as u64) < size {
        let error = "the file became shorter while it was being sent";
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, error));
    }
    Ok((file, chunk))
}

/// 按扩展名判断类型，与 Python `mimetypes` 对媒体目录中常见文件的结果相同。
///
/// 其余都是 `application/octet-stream`，HTML、SVG 与脚本也不例外：
/// 媒体目录里的文件不能在本站的源下执行。
#[must_use]
pub fn guess_type(path: &str) -> &'static str {
    let extension = Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str());
    match extension.unwrap_or_default().to_lowercase().as_str() {
        "jpg" | "jpeg" | "jpe" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "heic" => "image/heic",
        "heif" => "image/heif",
        "tif" | "tiff" => "image/tiff",
        "ico" => "image/vnd.microsoft.icon",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mov" | "qt" => "video/quicktime",
        "mpg" | "mpeg" | "mpe" | "mpa" | "m1v" => "video/mpeg",
        "avi" => "video/x-msvideo",
        "mp3" | "mp2" => "audio/mpeg",
        "aac" | "adts" | "ass" => "audio/aac",
        "opus" => "audio/opus",
        "wav" => "audio/x-wav",
        "srt" | "txt" => "text/plain; charset=utf-8",
        "vtt" => "text/vtt; charset=utf-8",
        _ => "application/octet-stream",
    }
}
