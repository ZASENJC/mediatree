use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

const MIB: usize = 1024 * 1024;
/// 两个 ffmpeg 各按上限预留 128 MiB，其余给缓存里留着的大字幕。
const TOTAL: usize = 320 * MIB;
/// 普通字幕只有几百 KB，不计入总量，也就不必排在大字幕后面。
const SMALL: usize = 4 * MIB;
/// 网关最多等 120 秒，其中转换自己可能用 30 秒。
const PATIENCE: Duration = Duration::from_secs(60);

/// 同时留在内存里的大字幕的总量，从开始读取算到响应发完。
pub(crate) struct Budget(Arc<Semaphore>);

impl Default for Budget {
    fn default() -> Self {
        Self(Arc::new(Semaphore::new(units(TOTAL) as usize)))
    }
}

impl Budget {
    /// 为 `size` 字节留出位置，久等不到时为 `None`。
    pub(crate) async fn reserve(&self, size: usize) -> Option<Reserved> {
        let permit = Arc::clone(&self.0).acquire_many_owned(units(size));
        let permit = tokio::time::timeout(PATIENCE, permit).await.ok()?.ok()?;
        Some(Reserved(permit))
    }
}

/// 以 MiB 计。
fn units(size: usize) -> u32 {
    if size <= SMALL {
        return 0;
    }
    u32::try_from(size.div_ceil(MIB)).unwrap_or(u32::MAX)
}

pub(crate) struct Reserved(OwnedSemaphorePermit);

impl Reserved {
    /// 退还多留的部分，其余随 `text` 的最后一份引用一起释放。
    pub(crate) fn hold(self, mut text: String) -> Bytes {
        let Self(mut permit) = self;
        let unused = permit
            .num_permits()
            .saturating_sub(units(text.len()) as usize);
        drop(permit.split(unused));
        text.shrink_to_fit();
        Bytes::from_owner(Held {
            text,
            _permit: permit,
        })
    }
}

struct Held {
    text: String,
    _permit: OwnedSemaphorePermit,
}

impl AsRef<[u8]> for Held {
    fn as_ref(&self) -> &[u8] {
        self.text.as_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // DIFF-112
    #[tokio::test(start_paused = true)]
    async fn large_subtitles_wait_until_earlier_ones_are_sent() {
        let budget = Budget::default();
        let first = budget.reserve(TOTAL / 2).await.unwrap();
        let first = first.hold("x".repeat(5 * MIB));
        assert_eq!(budget.0.available_permits(), 320 - 5);
        let second = budget.reserve(TOTAL - 5 * MIB).await.unwrap();
        assert!(budget.reserve(SMALL + 1).await.is_none());
        // 小字幕不受影响。
        assert_eq!(budget.reserve(SMALL).await.unwrap().hold("a".into()), "a");

        let sending = first.slice(1..);
        drop((first, second));
        assert_eq!(budget.0.available_permits(), 320 - 5);
        let waiting = budget.reserve(TOTAL);
        let (granted, ()) = tokio::join!(waiting, async {
            tokio::time::sleep(PATIENCE / 2).await;
            drop(sending);
        });
        assert!(granted.is_some());
    }
}
