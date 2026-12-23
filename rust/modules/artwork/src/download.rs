use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use mt_net::{fetch_image, Hosts, Image, NetError, Transport, IMAGE_TIMEOUT};
use tokio::sync::Semaphore;
use tokio::time::Instant;

use crate::files::{Files, Shelf};
use crate::flights::Flights;
use crate::keys;
use crate::picture::Recipe;
use crate::render::Renderer;

/// 存盘用的下载多等一会儿，与 Python 相同。
const STORE_TIMEOUT: Duration = Duration::from_secs(30);
/// 同时下载这么多张。每张最多 8 MiB，下载完还要等着处理。
const CONCURRENT: usize = 6;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchError {
    /// 地址不在允许的范围内。
    Refused(String),
    Download(String),
    /// 下载到的内容不能当图片用。
    Picture(String),
    Store(String),
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(reason) => write!(formatter, "图片地址不可用：{reason}"),
            Self::Download(reason) => write!(formatter, "图片下载失败：{reason}"),
            Self::Picture(reason) => formatter.write_str(reason),
            Self::Store(reason) => write!(formatter, "图片保存失败：{reason}"),
        }
    }
}

impl std::error::Error for FetchError {}

impl From<NetError> for FetchError {
    fn from(error: NetError) -> Self {
        match error {
            NetError::InvalidUrl
            | NetError::HostNotAllowed(_)
            | NetError::AddressNotAllowed { .. } => Self::Refused(error.to_string()),
            NetError::NotAnImage => Self::Picture(error.to_string()),
            error => Self::Download(error.to_string()),
        }
    }
}

/// 下载并压缩好的图片。
#[derive(Debug, Clone)]
pub enum Fetched {
    Saved,
    /// 存盘失败，例如磁盘已满。
    Unsaved {
        jpeg: Bytes,
        reason: String,
    },
}

struct Terms<'a> {
    headers: &'a [(String, String)],
    silence: Duration,
    /// 页面正在等待，刚失败过的地址不再试。
    skip_failed: bool,
}

/// 下载图片，压缩后存盘。
#[derive(Debug)]
pub struct Downloads {
    transport: Arc<dyn Transport>,
    /// 启用中的上传插件声明的网站。
    plugin_hosts: Mutex<Hosts>,
    files: Files,
    renderer: Renderer,
    slots: Semaphore,
    flights: Flights<Result<Fetched, FetchError>>,
    failures: Failures,
}

impl Downloads {
    #[must_use]
    pub fn new(transport: Arc<dyn Transport>, files: Files, renderer: Renderer) -> Self {
        Self {
            transport,
            plugin_hosts: Mutex::default(),
            files,
            renderer,
            slots: Semaphore::new(CONCURRENT),
            flights: Flights::default(),
            failures: Failures::default(),
        }
    }

    /// 换掉上传插件的网站名单。刚才因名单被拒绝的地址可以立即重试。
    pub fn allow<'a>(&self, hosts: impl Iterator<Item = &'a str>) {
        // 一个插件写错了，不影响其他插件。
        let hosts = hosts.filter(|host| Hosts::new([host]).is_ok());
        let hosts = Hosts::new(hosts).unwrap_or_default();
        let mut current = sdk::lock(&self.plugin_hosts);
        if *current != hosts {
            *current = hosts;
            self.failures.forget();
        }
    }

    /// 返回缓存键 `md5(url)[:16]`。文件已存在时不联网，同一地址同时只下载一次。
    pub async fn store(&self, shelf: Shelf, url: &str) -> Result<String, FetchError> {
        let terms = Terms {
            headers: &[],
            silence: STORE_TIMEOUT,
            skip_failed: false,
        };
        match self.fetch(shelf, url, terms).await? {
            Fetched::Saved => Ok(keys::digest(url)),
            Fetched::Unsaved { reason, .. } => Err(FetchError::Store(reason)),
        }
    }

    /// 页面要用、但文件丢失的图片：重新下载并存回。刚失败过的地址直接放弃。
    pub async fn restore(
        &self,
        shelf: Shelf,
        url: &str,
        headers: &[(String, String)],
    ) -> Result<Fetched, FetchError> {
        let terms = Terms {
            headers,
            silence: IMAGE_TIMEOUT,
            skip_failed: true,
        };
        self.fetch(shelf, url, terms).await
    }

    /// 原样取回，不存盘。刚失败过的地址直接放弃。
    pub async fn proxy(&self, url: &str, headers: &[(String, String)]) -> Result<Image, NetError> {
        let _slot = self.slots.acquire().await;
        self.failures.check(url)?;
        self.get(url, headers, IMAGE_TIMEOUT).await
    }

    async fn fetch(
        &self,
        shelf: Shelf,
        url: &str,
        terms: Terms<'_>,
    ) -> Result<Fetched, FetchError> {
        let key = keys::digest(url);
        let flight = format!("{}/{key}", shelf.directory());
        let work = self.download(shelf, url, &key, terms);
        self.flights.run(flight, work).await
    }

    async fn download(
        &self,
        shelf: Shelf,
        url: &str,
        key: &str,
        terms: Terms<'_>,
    ) -> Result<Fetched, FetchError> {
        let (files, wanted) = (self.files.clone(), key.to_owned());
        if sdk::web::blocking(move || files.claim(shelf, &wanted)).await {
            return Ok(Fetched::Saved);
        }
        let recipe = match shelf {
            Shelf::Covers => Recipe::COVER,
            Shelf::Stills | Shelf::Continue => Recipe::STILL,
        };
        let _slot = self.slots.acquire().await;
        if terms.skip_failed {
            self.failures.check(url)?;
        }
        let image = self.get(url, terms.headers, terms.silence).await?;
        let jpeg = self.renderer.jpeg(image.bytes, recipe).await;
        let jpeg = jpeg.map_err(|error| FetchError::Picture(error.to_string()))?;
        let (files, key, jpeg) = (self.files.clone(), key.to_owned(), Bytes::from(jpeg));
        let content = jpeg.clone();
        let saved = sdk::web::blocking(move || files.save(shelf, &key, &content)).await;
        Ok(match saved {
            Ok(()) => Fetched::Saved,
            Err(error) => Fetched::Unsaved {
                jpeg,
                reason: error.to_string(),
            },
        })
    }

    async fn get(
        &self,
        url: &str,
        headers: &[(String, String)],
        silence: Duration,
    ) -> Result<Image, NetError> {
        let plugin_hosts = sdk::lock(&self.plugin_hosts).clone();
        let transport = self.transport.as_ref();
        let image = fetch_image(transport, &plugin_hosts, url, headers, silence).await;
        self.failures.record(url, image.as_ref().err());
        image
    }
}

/// 最近失败的下载。页面上几十张图片不能各自等到超时，反复打开时也不必每次重试。
#[derive(Debug, Default)]
struct Failures(Mutex<HashMap<String, Instant>>);

impl Failures {
    const REMEMBERED: Duration = Duration::from_secs(60);

    fn forget(&self) {
        sdk::lock(&self.0).clear();
    }

    fn check(&self, url: &str) -> Result<(), NetError> {
        let failures = sdk::lock(&self.0);
        let recent = |key: &str| {
            let failed = failures.get(key);
            failed.is_some_and(|at| at.elapsed() < Self::REMEMBERED)
        };
        if recent(url) || recent(site(url)) {
            return Err(NetError::Upstream("刚刚失败过，稍后再试".to_owned()));
        }
        Ok(())
    }

    fn record(&self, url: &str, error: Option<&NetError>) {
        let mut failures = sdk::lock(&self.0);
        failures.retain(|_, at| at.elapsed() < Self::REMEMBERED);
        match error {
            None => {
                failures.remove(url);
                failures.remove(site(url));
            }
            // 连不上或超时，同一网站的其他图片也不用试了。
            Some(NetError::Timeout | NetError::Upstream(_)) => {
                failures.insert(site(url).to_owned(), Instant::now());
            }
            Some(_) => {
                failures.insert(url.to_owned(), Instant::now());
            }
        }
    }
}

/// `https://host/a/b` 的 `https://host`。
fn site(url: &str) -> &str {
    let host = url.find("://").map_or(0, |at| at + 3);
    let end = url[host..].find(['/', '?', '#']);
    end.map_or(url, |end| &url[..host + end])
}
