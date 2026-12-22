//! 返回磁盘文件的响应，经过真实连接。

use std::fs::{self, File, FileTimes};
use std::io::{self, Seek as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::extract::State;
use axum::http::header::{CACHE_CONTROL, ETAG, IF_RANGE, LAST_MODIFIED, RANGE};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode};
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use futures_util::StreamExt as _;
use sdk::web::{guess_type, ByteRange, OpenFile};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{UnixListener, UnixStream};
use tower::ServiceExt as _;

const LARGE: u64 = 64 * 1024 * 1024;
const OCTETS: HeaderValue = HeaderValue::from_static("application/octet-stream");

/// 内容为 0..=250 循环的文件；重复周期与分块大小互质，错位能被发现。
fn sample(dir: &Path, size: u64) -> File {
    let path = dir.join("sample");
    let bytes: Vec<u8> = (0..size).map(|index| (index % 251) as u8).collect();
    fs::write(&path, bytes).unwrap();
    File::options().read(true).write(true).open(path).unwrap()
}

/// 复制的句柄与原句柄共用读取位置，测试据此得知读到了哪里。
fn share(file: &File) -> OpenFile {
    OpenFile::new(file.try_clone().unwrap()).unwrap()
}

async fn send(State(file): State<Arc<File>>, headers: HeaderMap) -> Response {
    let extra = HeaderMap::from_iter([(CACHE_CONTROL, HeaderValue::from_static("no-cache"))]);
    share(&file).respond_cacheable(&headers, OCTETS, extra)
}

async fn connect(dir: &Path, file: &Arc<File>, request: &str) -> UnixStream {
    let socket = dir.join("files.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let router = Router::new().route("/", get(send));
    let app = router.with_state(Arc::clone(file));
    tokio::spawn(async move { axum::serve(listener, app).await });
    let mut stream = UnixStream::connect(socket).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    stream
}

/// 到空行为止的响应头。
async fn head(stream: &mut UnixStream) -> String {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(stream.read_u8().await.unwrap());
    }
    String::from_utf8(head).unwrap().to_lowercase()
}

async fn fetch(file: &Arc<File>, method: Method, headers: &[(HeaderName, &str)]) -> Response {
    let mut request = Request::builder().method(method);
    for (name, value) in headers {
        request = request.header(name, *value);
    }
    let router = Router::new().route("/", get(send));
    let app = router.with_state(Arc::clone(file));
    let request = request.body(axum::body::Body::empty()).unwrap();
    app.oneshot(request).await.unwrap()
}

async fn body(response: Response) -> Vec<u8> {
    let body = axum::body::to_bytes(response.into_body(), usize::MAX).await;
    body.unwrap().to_vec()
}

/// 期望值由 Starlette 1.11.2 的 `FileResponse` 在相同的修改时间与大小下给出。
#[test]
fn validators_match_starlette() {
    let dir = TempDir::new().unwrap();
    for (size, seconds, nanoseconds, etag, modified) in [
        (
            5,
            1_700_000_000,
            0,
            "566ac90eb3f60063615e7901edfbe068",
            "Tue, 14 Nov 2023 22:13:20 GMT",
        ),
        (
            5,
            1_700_000_000,
            123_456_789,
            "3a6fff042766bf338f435c6dca9ad08f",
            "Tue, 14 Nov 2023 22:13:20 GMT",
        ),
        (
            5,
            1_577_934_245,
            500_000_000,
            "ad62897dca631b190eba31dee5ba27f4",
            "Thu, 02 Jan 2020 03:04:05 GMT",
        ),
        (
            5,
            1_234_567_890,
            100_000_000,
            "845d481f9cd45b97d2534c70f75aee0b",
            "Fri, 13 Feb 2009 23:31:30 GMT",
        ),
        (
            0,
            0,
            1,
            "6d67c110ecca92fbcf4d876e0e10f720",
            "Thu, 01 Jan 1970 00:00:00 GMT",
        ),
        // HTTP 日期没有 1970 年以前的写法，Starlette 给出 1969 年。
        (
            5,
            -2,
            500_000_000,
            "89ee5ea44157f938f1d75365c32b436f",
            "Thu, 01 Jan 1970 00:00:00 GMT",
        ),
    ] {
        let file = sample(dir.path(), size);
        let whole = Duration::from_secs(i64::unsigned_abs(seconds));
        let time = match seconds {
            0.. => SystemTime::UNIX_EPOCH + whole,
            _ => SystemTime::UNIX_EPOCH - whole,
        } + Duration::from_nanos(nanoseconds);
        file.set_times(FileTimes::new().set_modified(time)).unwrap();
        assert_eq!(file.metadata().unwrap().mtime(), seconds);
        let response = share(&file).respond_cacheable(&HeaderMap::new(), OCTETS, HeaderMap::new());
        assert_eq!(response.headers()[ETAG], format!("\"{etag}\""), "{seconds}");
        assert_eq!(response.headers()[LAST_MODIFIED], modified);
    }
}

#[tokio::test]
async fn a_range_is_served_only_while_the_validator_matches() {
    let dir = TempDir::new().unwrap();
    let file = Arc::new(sample(dir.path(), 1000));
    let whole = fetch(&file, Method::GET, &[]).await;
    assert_eq!(whole.status(), StatusCode::OK);
    assert_eq!(whole.headers()[CACHE_CONTROL], "no-cache");
    let headers = whole.headers().clone();
    let content = body(whole).await;
    let (etag, modified) = (&headers[ETAG], &headers[LAST_MODIFIED]);
    let weak = format!("W/{}", etag.to_str().unwrap());
    for (validator, status) in [
        (etag.to_str().unwrap(), 206),
        (modified.to_str().unwrap(), 206),
        ("\"another\"", 200),
        (&weak, 200),
        ("Thu, 01 Jan 1970 00:00:00 GMT", 200),
        ("", 200),
    ] {
        let request = [(RANGE, "bytes=10-19"), (IF_RANGE, validator)];
        let reply = fetch(&file, Method::GET, &request).await;
        assert_eq!(reply.status().as_u16(), status, "{validator}");
        assert_eq!(reply.headers()[ETAG], etag);
        let expected = if status == 206 {
            &content[10..20]
        } else {
            &content[..]
        };
        assert_eq!(body(reply).await, expected, "{validator}");
    }
    let outside = fetch(&file, Method::GET, &[(RANGE, "bytes=1000-")]).await;
    assert_eq!(outside.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(outside.headers()["content-range"], "bytes */1000");
    assert!(!outside.headers().contains_key(CACHE_CONTROL));
}

#[tokio::test]
async fn a_replaced_file_does_not_mix_with_the_open_one() {
    let dir = TempDir::new().unwrap();
    let file = sample(dir.path(), 1_000_000);
    let response = share(&file).respond(ByteRange::Whole, OCTETS);
    let other = dir.path().join("other");
    fs::write(&other, vec![0; 10]).unwrap();
    fs::rename(other, dir.path().join("sample")).unwrap();
    let body = body(response).await;
    assert_eq!(body.len(), 1_000_000);
    assert!(body
        .iter()
        .enumerate()
        .all(|(at, byte)| *byte == (at % 251) as u8));
}

#[tokio::test]
async fn head_sends_the_headers_and_does_not_read() {
    let dir = TempDir::new().unwrap();
    let file = Arc::new(sample(dir.path(), LARGE));
    let request = "HEAD / HTTP/1.1\r\nhost: x\r\nconnection: close\r\n\r\n";
    let mut stream = connect(dir.path(), &file, request).await;
    let head = head(&mut stream).await;
    assert!(head.starts_with("http/1.1 200"), "{head}");
    assert!(
        head.contains(&format!("content-length: {LARGE}\r\n")),
        "{head}"
    );
    assert!(
        head.contains("etag: ") && head.contains("accept-ranges: bytes"),
        "{head}"
    );
    assert_eq!(stream.read_to_end(&mut Vec::new()).await.unwrap(), 0);
    assert_eq!((&*file).stream_position().unwrap(), 0);
}

#[tokio::test]
async fn a_file_that_shrinks_breaks_the_connection() {
    let dir = TempDir::new().unwrap();
    let file = Arc::new(sample(dir.path(), LARGE));
    let request = "GET / HTTP/1.1\r\nhost: x\r\n\r\n";
    let mut stream = connect(dir.path(), &file, request).await;
    let head = head(&mut stream).await;
    assert!(
        head.contains(&format!("content-length: {LARGE}\r\n")),
        "{head}"
    );
    file.set_len(LARGE / 2).unwrap();
    let mut received = Vec::new();
    // 没有 `connection: close`，读到末尾说明服务端主动断开。
    stream.read_to_end(&mut received).await.unwrap();
    assert!(received.len() as u64 <= LARGE / 2, "{}", received.len());
    assert!(received
        .iter()
        .enumerate()
        .all(|(at, byte)| *byte == (at % 251) as u8));

    let mut body = share(&file)
        .respond(ByteRange::Whole, OCTETS)
        .into_body()
        .into_data_stream();
    body.next().await.unwrap().unwrap();
    file.set_len(300_000).unwrap();
    let error = body.next().await.unwrap().unwrap_err();
    assert!(error.to_string().contains("became shorter"), "{error}");
}

#[tokio::test]
async fn reading_follows_the_client_and_stops_when_it_leaves() {
    let dir = TempDir::new().unwrap();
    let file = Arc::new(sample(dir.path(), LARGE));
    let position = || (&*file).stream_position().unwrap();
    let mut stream = connect(dir.path(), &file, "GET / HTTP/1.1\r\nhost: x\r\n\r\n").await;
    head(&mut stream).await;
    let settle = || tokio::time::sleep(Duration::from_millis(300));
    settle().await;
    // 客户端不收，读取停在传输缓冲区装满的地方。
    let waiting = position();
    assert!(waiting < LARGE / 8, "{waiting}");
    let mut some = vec![0; 4 * 1024 * 1024];
    stream.read_exact(&mut some).await.unwrap();
    settle().await;
    let resumed = position();
    assert!(resumed > waiting && resumed < LARGE / 4, "{resumed}");
    drop(stream);
    settle().await;
    assert_eq!(position(), resumed);
}

#[test]
fn only_regular_files_are_accepted() {
    let dir = TempDir::new().unwrap();
    let error = OpenFile::new(File::open(dir.path()).unwrap()).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn types_follow_the_extension() {
    for (path, expected) in [
        ("a/海报.JPG", "image/jpeg"),
        ("movie.chs.srt", "text/plain; charset=utf-8"),
        ("movie.ass", "audio/aac"),
        ("page.html", "application/octet-stream"),
        ("logo.svg", "application/octet-stream"),
        (".png", "application/octet-stream"),
        ("folder.jpg/file", "application/octet-stream"),
        ("", "application/octet-stream"),
    ] {
        assert_eq!(guess_type(path), expected, "{path}");
    }
}
