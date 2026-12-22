use std::collections::HashMap;
use std::fs::File;
use std::future::Future;
use std::io::{self, Read as _};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime};

use bytes::Bytes;
use mt_fs::{PathError, Root};
use mt_proc::{Pool, Spec, Timeouts};
use sdk::web;
use tokio::sync::{OnceCell, Semaphore};

use crate::budget::{Budget, Reserved};
use crate::external::ExternalSubtitle;
use crate::{encoding, webvtt};

/// 字幕组的 ASS 常内嵌整套中文字体，几十 MB 很常见。
pub(crate) const MAX_SUBTITLE: usize = 128 * 1024 * 1024;
const MAX_CACHED_BYTES: usize = 32 * 1024 * 1024;
const MAX_CACHED: usize = 256;
/// 判断 `.sub` 的编码只看开头：它也可能是几十 MB 的图形字幕。
const SAMPLE: u64 = 64 * 1024;

const ASS: &str = "text/plain; charset=utf-8";
const WEBVTT: &str = "text/vtt; charset=utf-8";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Converted {
    pub(crate) text: Bytes,
    pub(crate) content_type: &'static str,
}

/// 没有字幕可给的原因，细节已经写进日志。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Problem {
    /// 文件打不开、无法转换或没有内容。
    Unreadable,
    /// 超过 [`MAX_SUBTITLE`]。
    TooLarge,
    /// 等不到内存额度。
    Busy,
}

type Outcome = Result<Converted, Problem>;

impl Converted {
    fn new(text: Bytes, content_type: &'static str) -> Outcome {
        if text.is_empty() {
            return Err(Problem::Unreadable);
        }
        Ok(Self { text, content_type })
    }
}

/// 文件变了键就不同，旧结果不会再被取到。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    path: String,
    modified: SystemTime,
    size: u64,
    /// 内嵌字幕的流编号。
    stream: Option<i64>,
}

pub(crate) struct Converter {
    ffmpeg: Pool,
    /// 限制同时解码的字幕文件。
    readers: Semaphore,
    budget: Budget,
    cache: Cache,
}

impl Converter {
    pub(crate) fn new() -> Self {
        Self {
            ffmpeg: Pool::new(2),
            readers: Semaphore::new(4),
            budget: Budget::default(),
            cache: Cache::default(),
        }
    }

    /// 内嵌字幕。ASS 原样取出，其余转成 WebVTT。
    pub(crate) async fn embedded(
        &self,
        media_root: &Path,
        video: &str,
        stream: i64,
        codec: &str,
    ) -> Outcome {
        let (_, mut key) = locate(media_root, video).await?;
        key.stream = Some(stream);
        let input = ["-y", "-i", video, "-map", &format!("0:{stream}")].map(str::to_owned);
        let convert = async {
            if matches!(codec.to_lowercase().as_str(), "ass" | "ssa") {
                // ffmpeg 没有名为 ssa 的封装格式，两者都用 ass。
                match self.run(&input, ["-c:s", "copy", "-f", "ass", "-"]).await {
                    Err(Problem::Unreadable) => {}
                    Err(problem) => return Err(problem),
                    Ok((text, reserved)) => return Converted::new(reserved.hold(text), ASS),
                }
            }
            self.webvtt(&input).await
        };
        self.cache.get(key, convert).await
    }

    pub(crate) async fn external(&self, media_root: &Path, subtitle: &ExternalSubtitle) -> Outcome {
        let path = subtitle.path.as_str();
        let (file, key) = locate(media_root, path).await?;
        let language = subtitle.language;
        if subtitle.web_supported() {
            let size = usize::try_from(key.size).unwrap_or(usize::MAX);
            if size > MAX_SUBTITLE {
                tracing::warn!("字幕过大: {path}: {size} 字节");
                return Err(Problem::TooLarge);
            }
            let reserved = self.reserve(size).await?;
            let reading = self.readers.acquire().await;
            let format = subtitle.format.clone();
            let text = web::blocking(move || read_text(file, size, &format, language)).await;
            drop(reading);
            let (text, content_type) = text.map_err(|error| {
                tracing::warn!("无法读取字幕: {path}: {error}");
                Problem::Unreadable
            })?;
            return Converted::new(reserved.hold(text), content_type);
        }
        let mut input = vec!["-y".to_owned()];
        if subtitle.format == "sub" {
            let sample = web::blocking(move || {
                let mut sample = Vec::new();
                file.take(SAMPLE).read_to_end(&mut sample).map(|_| sample)
            });
            let sample = sample.await.map_err(|_| Problem::Unreadable)?;
            let encoding = encoding::detect(&sample, language);
            input.extend(["-sub_charenc".to_owned(), encoding.name().to_owned()]);
        }
        input.extend(["-i".to_owned(), path.to_owned()]);
        self.cache.get(key, self.webvtt(&input)).await
    }

    async fn reserve(&self, size: usize) -> Result<Reserved, Problem> {
        let reserved = self.budget.reserve(size).await;
        reserved.ok_or_else(|| {
            tracing::warn!("等待字幕内存额度超时");
            Problem::Busy
        })
    }

    async fn webvtt(&self, input: &[String]) -> Outcome {
        let output = ["-c:s", "webvtt", "-f", "webvtt", "-"];
        let (text, reserved) = self.run(input, output).await?;
        Converted::new(reserved.hold(webvtt::clean(&text)), WEBVTT)
    }

    /// ffmpeg 的输出。事先不知道大小，按上限预留。
    async fn run(
        &self,
        input: &[String],
        output: [&str; 5],
    ) -> Result<(String, Reserved), Problem> {
        let reserved = self.reserve(MAX_SUBTITLE).await?;
        let args = input.iter().map(String::as_str).chain(output);
        let spec = Spec::ffmpeg(args)
            .with_timeout(Some(Timeouts::SUBTITLE))
            .with_stdout_limit(MAX_SUBTITLE);
        let (problem, reason) = match self.ffmpeg.run(spec).await {
            Ok(output) if output.stdout_truncated => (Problem::TooLarge, "字幕过大".to_owned()),
            Ok(output) if output.success() && !output.stdout.is_empty() => {
                return Ok((encoding::utf8(output.stdout), reserved));
            }
            Ok(output) => {
                let stderr = output.stderr.as_str();
                let reason = format!("退出码 {:?}: {stderr}", output.code);
                (Problem::Unreadable, reason)
            }
            Err(error) => (Problem::Unreadable, error.to_string()),
        };
        tracing::warn!("字幕转换失败: {}: {reason}", input.join(" "));
        Err(problem)
    }
}

/// 打开媒体目录内的文件。只有 [`Key::stream`] 需要由调用者补上。
async fn locate(media_root: &Path, path: &str) -> Result<(File, Key), Problem> {
    let (root, owned) = (media_root.to_owned(), path.to_owned());
    let open = move || {
        let file = Root::new(root)?.open_library_file(&std::path::absolute(&owned)?)?;
        let metadata = file.metadata()?;
        let key = Key {
            path: owned,
            modified: metadata.modified()?,
            size: metadata.len(),
            stream: None,
        };
        Ok::<_, PathError>((file, key))
    };
    web::blocking(open).await.map_err(|error| {
        tracing::warn!("无法打开文件: {path}: {error}");
        Problem::Unreadable
    })
}

fn read_text(
    file: File,
    size: usize,
    format: &str,
    language: &str,
) -> io::Result<(String, &'static str)> {
    let mut bytes = Vec::with_capacity(size + 1);
    file.take(size as u64).read_to_end(&mut bytes)?;
    let (text, encoding) = encoding::decode(bytes, language);
    tracing::debug!("字幕按 {} 读取", encoding.name());
    Ok(match format {
        _ if text.is_empty() => (text, WEBVTT),
        "ass" | "ssa" => (text, ASS),
        "srt" => (webvtt::from_srt(&text), WEBVTT),
        _ => (webvtt::with_header(text.into()), WEBVTT),
    })
}

type Cell = Arc<OnceCell<Outcome>>;

struct Entry {
    cell: Cell,
    used: Instant,
}

impl Entry {
    fn size(&self) -> usize {
        match self.cell.get() {
            Some(Ok(converted)) => converted.text.len(),
            _ => 0,
        }
    }
}

/// ffmpeg 转换的结果，按最近使用保留；同一字幕的并发请求只转换一次。
#[derive(Default)]
struct Cache {
    entries: Mutex<HashMap<Key, Entry>>,
}

impl Cache {
    /// 失败的结果只给正在等待的请求，之后的请求重新转换。
    async fn get(&self, key: Key, convert: impl Future<Output = Outcome>) -> Outcome {
        let cell = {
            let mut entries = sdk::lock(&self.entries);
            // 发起转换的请求都断开后，留下的空位没有用处。
            entries
                .retain(|_, entry| entry.cell.initialized() || Arc::strong_count(&entry.cell) > 1);
            let entry = entries.entry(key.clone()).or_insert_with(|| Entry {
                cell: Cell::default(),
                used: Instant::now(),
            });
            entry.used = Instant::now();
            Arc::clone(&entry.cell)
        };
        let converted = cell.get_or_init(|| convert).await.clone();
        self.trim();
        converted
    }

    fn trim(&self) {
        let mut entries = sdk::lock(&self.entries);
        // 放不下的大字幕不保留，免得先把其他结果都挤掉。
        entries.retain(|_, entry| {
            !matches!(entry.cell.get(), Some(Err(_))) && entry.size() <= MAX_CACHED_BYTES
        });
        let mut total: usize = entries.values().map(Entry::size).sum();
        while total > MAX_CACHED_BYTES || entries.len() > MAX_CACHED {
            let finished = entries.iter().filter(|(_, entry)| entry.cell.initialized());
            let Some(oldest) = finished.min_by_key(|(_, entry)| entry.used) else {
                return;
            };
            let oldest = oldest.0.clone();
            total -= entries.remove(&oldest).map_or(0, |entry| entry.size());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn key(path: &str) -> Key {
        Key {
            path: path.to_owned(),
            modified: SystemTime::UNIX_EPOCH,
            size: 1,
            stream: Some(2),
        }
    }

    fn text(size: usize) -> Outcome {
        Converted::new("x".repeat(size).into(), WEBVTT)
    }

    const FAILED: Outcome = Err(Problem::Unreadable);

    #[tokio::test]
    async fn concurrent_requests_convert_once_and_failures_are_retried() {
        let (cache, runs) = (Cache::default(), AtomicUsize::new(0));
        let convert = |result: Outcome| {
            cache.get(key("a"), async {
                runs.fetch_add(1, Ordering::Relaxed);
                tokio::task::yield_now().await;
                result
            })
        };
        assert_eq!(
            tokio::join!(convert(FAILED), convert(FAILED)),
            (FAILED, FAILED)
        );
        assert_eq!(runs.load(Ordering::Relaxed), 1);
        assert!(sdk::lock(&cache.entries).is_empty());
        let both = tokio::join!(convert(text(1)), convert(FAILED));
        assert_eq!(both, (text(1), text(1)));
        assert_eq!(convert(FAILED).await, text(1));
        assert_eq!(runs.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn the_least_recently_used_results_make_room() {
        let cache = Cache::default();
        let third = MAX_CACHED_BYTES / 3;
        for path in ["a", "b", "c", "a", "d"] {
            cache.get(key(path), async { text(third) }).await.unwrap();
        }
        let kept = |path: &str| sdk::lock(&cache.entries).contains_key(&key(path));
        assert_eq!(["a", "b", "c", "d"].map(kept), [true, false, true, true]);
        let huge = cache.get(key("huge"), async { text(MAX_CACHED_BYTES + 1) });
        assert!(huge.await.is_ok());
        let kept = ["a", "c", "d", "huge"].map(kept);
        assert_eq!(kept, [true, true, true, false]);
        for index in 0..2 * MAX_CACHED {
            let path = format!("small-{index}");
            cache.get(key(&path), async { text(1) }).await.unwrap();
        }
        assert_eq!(sdk::lock(&cache.entries).len(), MAX_CACHED);
    }

    #[tokio::test]
    async fn an_abandoned_conversion_leaves_nothing_behind() {
        let cache = Cache::default();
        {
            let stuck = cache.get(key("a"), std::future::pending());
            tokio::pin!(stuck);
            tokio::select! { biased;
                _ = &mut stuck => unreachable!(),
                () = std::future::ready(()) => {}
            }
        }
        cache.get(key("b"), async { text(1) }).await.unwrap();
        assert_eq!(sdk::lock(&cache.entries).len(), 1);
    }
}
