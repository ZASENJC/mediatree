//! 临时媒体库、可编程的上游和挂载好的模块。

#![allow(dead_code)]

use std::collections::HashMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use artwork::Artwork;
use image::{ImageFormat, Rgb, RgbImage};
use mt_net::{Hop, NetError, Response, SendFuture, Transport};
use sdk::context::ModulePaths;
use sdk::testkit::{TestApp, TestWorld};

/// 状态码、类型与内容。
type Page = (u16, String, Vec<u8>);

/// 按网址回答的上游，记录每次请求。没有登记的网址返回 404。
#[derive(Debug, Default)]
pub struct Upstream {
    pages: Mutex<HashMap<String, Page>>,
    pub requests: Mutex<Vec<Hop>>,
    pub delay: Mutex<Duration>,
    running: AtomicUsize,
    /// 同时进行的请求最多有几个。
    pub most: AtomicUsize,
}

impl Upstream {
    pub fn page(&self, url: &str, status: u16, content_type: &str, body: Vec<u8>) {
        let page = (status, content_type.to_owned(), body);
        self.pages.lock().unwrap().insert(url.to_owned(), page);
    }

    pub fn image(&self, url: &str, body: Vec<u8>) {
        self.page(url, 200, "image/jpeg", body);
    }

    pub fn hits(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

impl Transport for Upstream {
    fn send(&self, hop: Hop) -> SendFuture<'_> {
        Box::pin(async move {
            let page = self.pages.lock().unwrap().get(hop.url.as_str()).cloned();
            self.requests.lock().unwrap().push(hop);
            let delay = *self.delay.lock().unwrap();
            let running = self.running.fetch_add(1, Ordering::Relaxed) + 1;
            self.most.fetch_max(running, Ordering::Relaxed);
            tokio::time::sleep(delay).await;
            self.running.fetch_sub(1, Ordering::Relaxed);
            let (status, content_type, body) = page.ok_or(NetError::Status(404))?;
            Ok(Response {
                status,
                headers: vec![("content-type".to_owned(), content_type)],
                body: body.into(),
            })
        })
    }
}

/// 一个媒体库，数据来自 `seed.sql`。
pub struct Fixture {
    pub world: TestWorld,
    pub upstream: Arc<Upstream>,
}

impl Fixture {
    pub async fn new() -> Self {
        let world = TestWorld::new("artwork").await;
        let root = world.dir().canonicalize().unwrap();
        let media = root.join("media");
        for folder in [
            "Anime/Film",
            "Anime/Show/S1/sp",
            "Anime/Only/sp",
            "Anime/S_1",
            "Off",
        ] {
            std::fs::create_dir_all(media.join(folder)).unwrap();
        }
        let database = root.join("browser.db");
        let (connection, _) = mt_store::open_and_migrate(&database).unwrap();
        let seed = include_str!("seed.sql").replace("@MEDIA@", media.to_str().unwrap());
        connection.execute_batch(&seed).unwrap();
        let world = world.with_paths(ModulePaths {
            data_dir: Some(root.join("data")),
            db_path: Some(database),
            media_root: Some(media),
            ..ModulePaths::default()
        });
        Self {
            world,
            upstream: Arc::default(),
        }
    }

    pub async fn mount(&self) -> TestApp<Artwork> {
        self.mount_generation(1).await
    }

    pub async fn mount_generation(&self, generation: u64) -> TestApp<Artwork> {
        let upstream = Arc::clone(&self.upstream);
        let build = |platform| Artwork::with_transport(platform, upstream).unwrap();
        self.world.mount_generation(generation, build).await
    }

    pub fn data(&self, relative: &str) -> PathBuf {
        self.root().join("data").join(relative)
    }

    pub fn media(&self, relative: &str) -> PathBuf {
        self.root().join("media").join(relative)
    }

    pub fn library(&self) -> String {
        self.media("Anime").to_str().unwrap().to_owned()
    }

    /// 在数据目录里放一个文件，修改时间是 `days` 天前。
    pub fn put(&self, relative: &str, content: &[u8], days: u64) -> PathBuf {
        let path = self.data(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        let age = Duration::from_secs(days * 24 * 3600);
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(std::time::SystemTime::now() - age)
            .unwrap();
        path
    }

    pub fn write(&self, sql: &str) {
        let (connection, _) = mt_store::open_and_migrate(&self.database()).unwrap();
        connection.execute_batch(sql).unwrap();
    }

    pub fn database(&self) -> PathBuf {
        self.root().join("browser.db")
    }

    fn root(&self) -> PathBuf {
        self.world.dir().canonicalize().unwrap()
    }
}

/// `width`×`height` 的彩色图片。
pub fn picture(width: u32, height: u32, format: ImageFormat) -> Vec<u8> {
    let picture = RgbImage::from_fn(width, height, |x, y| {
        Rgb([(x * 255 / width) as u8, (y * 255 / height) as u8, 120])
    });
    let mut raw = Cursor::new(Vec::new());
    picture.write_to(&mut raw, format).unwrap();
    raw.into_inner()
}

/// 解码并返回尺寸，内容残缺时 panic。
pub fn size(jpeg: &[u8]) -> (u32, u32) {
    assert!(jpeg.ends_with(&[0xFF, 0xD9]), "the JPEG is not complete");
    let picture = image::load_from_memory_with_format(jpeg, ImageFormat::Jpeg).unwrap();
    (picture.width(), picture.height())
}

/// 用 ffmpeg 生成一段视频。
pub fn video(path: &Path, seconds: u32) {
    let source = format!("testsrc=size=1280x720:rate=5:duration={seconds}");
    let status = Command::new("ffmpeg")
        .args(["-loglevel", "error", "-y", "-f", "lavfi", "-i", &source])
        .args(["-c:v", "mpeg4"])
        .arg(path)
        .status()
        .expect("ffmpeg is on PATH");
    assert!(status.success());
}

/// 目录里的文件名，按名称排序；目录不存在时为空。
pub fn listing(directory: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(directory).into_iter().flatten().flatten();
    let files = entries.filter(|entry| entry.path().is_file());
    let mut names: Vec<_> = files
        .map(|entry| entry.file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// 只有一个字段的 multipart 请求体，返回类型与内容。
pub fn form(name: &str, file_name: Option<&str>, content: &[u8]) -> (String, Vec<u8>) {
    const BOUNDARY: &str = "mediatree-boundary";
    let file_name = file_name.map_or(String::new(), |name| format!("; filename=\"{name}\""));
    let mut body = format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"{file_name}\r\n\r\n"
    )
    .into_bytes();
    body.extend(content);
    body.extend(format!("\r\n--{BOUNDARY}--\r\n").into_bytes());
    let content_type = format!("multipart/form-data; boundary={BOUNDARY}");
    (content_type, body)
}
