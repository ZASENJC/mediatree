use std::io::Write as _;
use std::sync::Arc;

use axum::body::Bytes;
use mt_proc::{Pool, Spec};
use tokio::sync::Semaphore;

use crate::files::{Files, Shelf};
use crate::picture::{self, PictureError, Recipe, MAX_PIXELS};

const MEGAPIXEL: u64 = 1_000_000;
/// 小图也按这么多像素（百万）计，同时最多处理 4 张。
const LEAST_WEIGHT: u32 = 12;
/// 经 ffmpeg 转换的图片以未压缩的形式传回，上限更低。
const MAX_CONVERTED_PIXELS: u64 = 16_000_000;

/// 图片处理。所有在处理的图片合计不超过 [`MAX_PIXELS`]，内存因此有上限。
#[derive(Debug, Clone)]
pub struct Renderer {
    memory: Arc<Semaphore>,
    ffmpeg: Pool,
    files: Files,
}

impl Renderer {
    #[must_use]
    pub fn new(ffmpeg: Pool, files: Files) -> Self {
        Self {
            memory: Arc::new(Semaphore::new((MAX_PIXELS / MEGAPIXEL) as usize)),
            ffmpeg,
            files,
        }
    }

    /// 任意图片转成 JPEG。
    pub async fn jpeg(&self, raw: Bytes, recipe: Recipe) -> Result<Vec<u8>, PictureError> {
        match self.decode(raw.clone(), recipe).await {
            Err(PictureError::Unsupported(reason)) => {
                let demuxer =
                    picture::ffmpeg_demuxer(&raw).ok_or(PictureError::Unsupported(reason))?;
                let plain = self.convert(raw, demuxer).await.ok_or_else(|| {
                    let limit = MAX_CONVERTED_PIXELS / 10_000;
                    let reason = format!("文件已损坏，或超过这种格式的上限 {limit} 万像素");
                    PictureError::Unsupported(reason)
                })?;
                self.decode(plain.into(), recipe).await
            }
            outcome => outcome,
        }
    }

    async fn decode(&self, raw: Bytes, recipe: Recipe) -> Result<Vec<u8>, PictureError> {
        let megapixels = picture::pixels(&raw)?.div_ceil(MEGAPIXEL) as u32;
        let _permit = self
            .memory
            .acquire_many(megapixels.max(LEAST_WEIGHT))
            .await
            .map_err(|error| PictureError::Unreadable(error.to_string()))?;
        let work = move || picture::to_jpeg(&raw, recipe);
        // 解码器遇到畸形数据若崩溃，只算这张图片无法识别。
        tokio::task::spawn_blocking(work)
            .await
            .unwrap_or_else(|error| Err(PictureError::Unreadable(error.to_string())))
    }

    /// 用 ffmpeg 转成 PPM。AVIF 需要随机读取，不能走管道，所以先存成临时文件。
    async fn convert(&self, raw: Bytes, demuxer: &str) -> Option<Vec<u8>> {
        let directory = self.files.directory(Shelf::Covers);
        let scratch = sdk::web::blocking(move || {
            std::fs::create_dir_all(&directory)?;
            // 名字与原子写入的临时文件同类，进程被杀后由清扫删除。
            let mut builder = tempfile::Builder::new();
            let mut file = builder
                .prefix(".mt-")
                .suffix(".tmp")
                .tempfile_in(directory)?;
            file.write_all(&raw)?;
            Ok::<_, std::io::Error>(file)
        });
        let scratch = scratch
            .await
            .inspect_err(|error| tracing::warn!(%error, "无法保存待转换的图片"))
            .ok()?;
        let limit = MAX_CONVERTED_PIXELS.to_string();
        let input = format!("file:{}", scratch.path().display());
        let args = [
            ["-hide_banner", "-nostdin"],
            ["-loglevel", "error"],
            ["-protocol_whitelist", "file"],
            ["-max_pixels", &limit],
            ["-f", demuxer],
            ["-i", &input],
            ["-frames:v", "1"],
            ["-pix_fmt", "rgb24"],
            // 默认的快速换算每个像素会差 1 左右。
            ["-sws_flags", "accurate_rnd+full_chroma_int"],
            ["-c:v", "ppm"],
            ["-f", "image2pipe"],
        ];
        let args = args.into_iter().flatten().chain(["-"]);
        let spec = Spec::ffmpeg(args).with_stdout_limit(MAX_CONVERTED_PIXELS as usize * 3 + 64);
        match self.ffmpeg.run(spec).await {
            Ok(output) if output.success() && !output.stdout_truncated => Some(output.stdout),
            Ok(output) => {
                tracing::debug!(stderr = %output.stderr, "ffmpeg 不能转换这张图片");
                None
            }
            Err(error) => {
                tracing::warn!(%error, "不能用 ffmpeg 转换图片");
                None
            }
        }
    }
}
