use std::fs::{File, Metadata};
use std::path::PathBuf;
use std::time::Duration;

use mt_fs::Root;
use mt_proc::{Pool, Spec, Timeouts};
use mt_store::queries::artwork::ArtworkSource;

use crate::files::{Files, Shelf};
use crate::flights::Flights;
use crate::keys;

/// 一帧画面最宽 640，远小于此。
const MAX_FRAME: usize = 8 * 1024 * 1024;

/// 从视频截取画面。
#[derive(Debug)]
pub struct Stills {
    ffmpeg: Pool,
    files: Files,
    flights: Flights<bool>,
}

impl Stills {
    #[must_use]
    pub fn new(ffmpeg: Pool, files: Files) -> Self {
        Self {
            ffmpeg,
            files,
            flights: Flights::default(),
        }
    }

    /// 没有任何封面时用第 1 秒的画面。
    pub async fn cover(&self, movie: &ArtworkSource) -> Option<File> {
        video(movie).await?;
        let key = keys::video_cover(&movie.path);
        self.frame(movie, key, 1.0).await
    }

    /// 剧集没有剧照时用第 30 秒的画面。
    pub async fn episode(&self, movie: &ArtworkSource) -> Option<File> {
        let key = keys::video_still(&movie.path, &video(movie).await?);
        self.frame(movie, key, 30.0).await
    }

    async fn frame(&self, movie: &ArtworkSource, key: String, at: f64) -> Option<File> {
        let cached = || {
            let (files, key) = (self.files.clone(), key.clone());
            sdk::web::blocking(move || files.open(Shelf::Stills, &key))
        };
        if let Some(file) = cached().await {
            return Some(file);
        }
        let work = async {
            let jpeg = self.capture(&movie.path, at, 480, Timeouts::VIDEO_STILL);
            let Some(jpeg) = jpeg.await else {
                return false;
            };
            self.save(Shelf::Stills, key.clone(), jpeg).await
        };
        self.flights.run(key.clone(), work).await;
        cached().await
    }

    /// 截取续播画面。`wanted` 在保存前再问一次，截图期间用户可能已经重置。
    pub async fn snapshot(
        &self,
        movie: &ArtworkSource,
        position: f64,
        wanted: impl FnOnce() -> bool,
    ) -> bool {
        if video(movie).await.is_none() {
            return false;
        }
        let at = position.max(1.0);
        let jpeg = self.capture(&movie.path, at, 640, Timeouts::CONTINUE_SNAPSHOT);
        let Some(jpeg) = jpeg.await else {
            return false;
        };
        let key = continue_key(&movie.path).await;
        wanted() && self.save(Shelf::Continue, key, jpeg).await
    }

    pub async fn open_snapshot(&self, movie: &ArtworkSource) -> Option<File> {
        let key = continue_key(&movie.path).await;
        let files = self.files.clone();
        sdk::web::blocking(move || files.open(Shelf::Continue, &key)).await
    }

    pub async fn remove_snapshot(&self, movie: &ArtworkSource) {
        let key = continue_key(&movie.path).await;
        let files = self.files.clone();
        let removed = sdk::web::blocking(move || files.remove(Shelf::Continue, &key)).await;
        if let Err(error) = removed {
            tracing::warn!(%error, "无法删除续播截图");
        }
    }

    /// 画面经管道收回再存盘：ffmpeg 不直接写数据目录，中途被杀不会留下残缺的图片。
    async fn capture(&self, path: &str, at: f64, width: u32, timeout: Duration) -> Option<Vec<u8>> {
        let at = format!("{at:.3}");
        let input = format!("file:{path}");
        let scale = format!("scale='min({width},iw)':-2");
        let args = [
            ["-hide_banner", "-nostdin"],
            ["-loglevel", "error"],
            ["-ss", &at],
            ["-i", &input],
            ["-frames:v", "1"],
            ["-vf", &scale],
            ["-c:v", "mjpeg"],
            ["-f", "image2pipe"],
        ];
        let spec = Spec::ffmpeg(args.into_iter().flatten().chain(["-"]))
            .with_timeout(Some(timeout))
            .with_stdout_limit(MAX_FRAME);
        match self.ffmpeg.run(spec).await {
            // 位置超过片长时 ffmpeg 正常退出，但没有画面。
            Ok(output) if output.success() && !output.stdout_truncated => {
                Some(output.stdout).filter(|jpeg| !jpeg.is_empty())
            }
            Ok(output) => {
                tracing::debug!(path, stderr = %output.stderr, "不能从视频截取画面");
                None
            }
            Err(error) => {
                tracing::warn!(path, %error, "不能从视频截取画面");
                None
            }
        }
    }

    async fn save(&self, shelf: Shelf, key: String, jpeg: Vec<u8>) -> bool {
        let files = self.files.clone();
        let saved = sdk::web::blocking(move || files.save(shelf, &key, &jpeg)).await;
        saved
            .inspect_err(|error| tracing::warn!(%error, "无法保存截图"))
            .is_ok()
    }
}

/// 视频文件的信息；不存在或不在媒体库内时没有。
async fn video(movie: &ArtworkSource) -> Option<Metadata> {
    let (media_root, path) = (movie.media_root.clone(), movie.path.clone());
    sdk::web::blocking(move || {
        let file = Root::new(media_root).ok()?.open_library_file(path.as_ref());
        file.ok()?.metadata().ok()
    })
    .await
}

/// 视频离线时退回只含路径的键，与 Python 相同。
async fn continue_key(path: &str) -> String {
    let path = PathBuf::from(path);
    sdk::web::blocking(move || match (path.canonicalize(), path.metadata()) {
        (Ok(resolved), Ok(metadata)) => keys::continue_snapshot(&resolved, &metadata),
        _ => keys::digest(format!("continue:{}", path.display())),
    })
    .await
}
