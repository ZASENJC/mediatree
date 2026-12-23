use std::collections::{BTreeSet, HashSet};
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mt_store::queries::artwork::{artwork_references, ArtworkReference};
use mt_store::queries::QueryError;
use mt_store::ReadOnlyStore;
use sdk::Database;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::files::{Entry, Files, Shelf};
use crate::keys;

const INTERVAL: Duration = Duration::from_secs(24 * 3600);
/// 新图片先存盘、后写进数据库；放置这么久还没人引用才算遗留。
const GRACE: Duration = Duration::from_secs(7 * 24 * 3600);
const LEDGER: &str = ".cleanup.json";

/// 定期删除没有影片使用的缓存图片。
#[derive(Debug, Clone)]
pub struct Cleanup {
    files: Files,
    running: Arc<Mutex<()>>,
    stopped: Arc<AtomicBool>,
}

/// 需要跨重启保留的状态。
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
struct Ledger {
    /// 上次清理的 Unix 时间。
    last_run: u64,
    /// 恢复备份之后已经重新扫描过的媒体库；平时为空值，表示可以清理。
    rescanned: Option<BTreeSet<String>>,
}

impl Cleanup {
    #[must_use]
    pub fn new(files: Files) -> Self {
        Self {
            files,
            running: Arc::default(),
            stopped: Arc::default(),
        }
    }

    /// 数据库换成了备份里的旧版本，正在进行的清理也要停下。
    pub async fn pause(&self) -> io::Result<()> {
        self.stopped.store(true, Ordering::Relaxed);
        self.edit(|ledger| ledger.rescanned = Some(BTreeSet::new()))
            .await
    }

    /// 记下一次完整的扫描，返回现在是否该清理。`enabled` 是全部启用的媒体库。
    pub async fn scanned(&self, library: String, enabled: Vec<String>) -> io::Result<bool> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.unwrap_or_default().as_secs();
        self.edit(move |ledger| {
            if let Some(rescanned) = &mut ledger.rescanned {
                rescanned.insert(library);
                if !enabled.iter().all(|library| rescanned.contains(library)) {
                    return false;
                }
                ledger.rescanned = None;
            }
            let due = now.saturating_sub(ledger.last_run) >= INTERVAL.as_secs();
            if due {
                ledger.last_run = now;
            }
            due
        })
        .await
        .inspect(|due| {
            if *due {
                self.stopped.store(false, Ordering::Relaxed);
            }
        })
    }

    async fn edit<T: Send + 'static>(
        &self,
        change: impl FnOnce(&mut Ledger) -> T + Send + 'static,
    ) -> io::Result<T> {
        let directory = self.files.directory(Shelf::Covers);
        sdk::web::blocking(move || {
            std::fs::create_dir_all(&directory)?;
            let stored = std::fs::read(directory.join(LEDGER)).unwrap_or_default();
            let mut ledger = serde_json::from_slice(&stored).unwrap_or_default();
            let outcome = change(&mut ledger);
            let root = mt_fs::Root::new(&directory).map_err(io::Error::other)?;
            let target = root.resolve_for_create(LEDGER).map_err(io::Error::other)?;
            mt_fs::write_atomic(&target, &serde_json::to_vec(&ledger)?)?;
            Ok(outcome)
        })
        .await
    }

    /// 数据库换掉或进程退出时中途停下没有影响，剩下的留给下一次。
    pub async fn run(&self, database: &Database) {
        let Ok(_running) = self.running.try_lock() else {
            return;
        };
        let files = self.files.clone();
        let listed = sdk::web::blocking(move || {
            files.sweep();
            let entries = Shelf::ALL.map(|shelf| files.entries(shelf));
            (entries, archived_keys(&files))
        });
        let ([covers, stills, snapshots], archived) = listed.await;
        let with_paths = stills.iter().chain(&snapshots).any(is_settled);
        let used = database
            .read(move |store| References::read(store, with_paths))
            .await;
        let mut used = match used {
            Ok(used) => used,
            Err(error) => {
                tracing::warn!(%error, "读不到影片，没有清理图片");
                return;
            }
        };
        // 影片可能在读数据库的前后移进或移出存档，所以前后各读一次。
        let files = self.files.clone();
        let again = sdk::web::blocking(move || archived_keys(&files)).await;
        match archived.and_then(|keys| Ok((keys, again?))) {
            Ok((before, after)) => used.keys.extend(before.into_iter().chain(after)),
            Err(error) => {
                tracing::warn!(%error, "读不到已移除影片的存档，没有清理图片");
                return;
            }
        }
        let cleanup = self.clone();
        let (count, bytes) = sdk::web::blocking(move || {
            let mut removed = (0, 0);
            if used.describes(&covers) {
                cleanup.remove(covers, &used.keys, &mut removed);
            }
            if with_paths {
                if let Some(keys) = cleanup.still_keys(used) {
                    cleanup.remove(stills, &keys, &mut removed);
                    cleanup.remove(snapshots, &keys, &mut removed);
                }
            }
            removed
        })
        .await;
        if count > 0 {
            tracing::info!(count, bytes, "清理了没有影片使用的图片");
        }
    }

    fn remove(&self, entries: Vec<Entry>, used: &HashSet<String>, removed: &mut (u64, u64)) {
        for entry in entries.iter().filter(|entry| is_settled(entry)) {
            if used.contains(&entry.key) || self.stopped.load(Ordering::Relaxed) {
                continue;
            }
            // 列目录之后可能又有影片用上了它，那时修改时间会刷新。
            let untouched = std::fs::metadata(&entry.path)
                .and_then(|metadata| metadata.modified())
                .is_ok_and(|modified| modified.elapsed().is_ok_and(|age| age > GRACE));
            if untouched && std::fs::remove_file(&entry.path).is_ok() {
                removed.0 += 1;
                removed.1 += entry.size;
            }
        }
    }

    /// 加上由视频文件推算出的截图键。任何一个视频读不到都返回 `None`：
    /// 磁盘可能离线，它的截图不能当成遗留。
    fn still_keys(&self, used: References) -> Option<HashSet<String>> {
        let mut keys = used.keys;
        for path in used.paths {
            let video = Path::new(&path);
            let (Ok(metadata), Ok(resolved)) = (video.metadata(), video.canonicalize()) else {
                tracing::info!(path, "有视频暂时读不到，这次不清理截图");
                return None;
            };
            if self.stopped.load(Ordering::Relaxed) {
                return None;
            }
            keys.insert(keys::video_cover(&path));
            keys.insert(keys::video_still(&path, &metadata));
            keys.insert(keys::continue_snapshot(&resolved, &metadata));
        }
        Some(keys)
    }
}

fn is_settled(entry: &Entry) -> bool {
    entry.age > GRACE
}

/// 存档里的影片随时可能恢复，它们的图片也算有人使用（DIFF-121）。
fn archived_keys(files: &Files) -> io::Result<HashSet<String>> {
    let mut keys = HashSet::new();
    mt_store::removed::artwork_references(files.data_dir(), |movie| {
        keys.extend(movie.cover_local.and_then(keys::stored).map(str::to_owned));
        keys.extend(image_keys(&movie));
    })?;
    Ok(keys)
}

/// 封面以外的本地图片，以及远程封面的缓存。
fn image_keys<'row>(movie: &ArtworkReference<'row>) -> impl Iterator<Item = String> + use<'row> {
    let images = [
        movie.fanart_local,
        movie.episode_still,
        movie.episode_still_local,
    ];
    let local = images.into_iter().flatten().filter_map(keys::stored);
    local
        .map(str::to_owned)
        .chain(movie.cover_remote.map(keys::digest))
}

/// 数据库里引用的图片。
#[derive(Debug, Default)]
struct References {
    keys: HashSet<String>,
    covers: HashSet<String>,
    paths: Vec<String>,
}

impl References {
    fn read(store: &ReadOnlyStore, with_paths: bool) -> Result<Self, QueryError> {
        let mut used = Self::default();
        artwork_references(store.connection(), |movie| {
            used.covers
                .extend(movie.cover_local.and_then(keys::stored).map(str::to_owned));
            used.keys.extend(image_keys(&movie));
            if with_paths {
                used.paths.push(movie.path.to_owned());
            }
        })?;
        used.keys.extend(used.covers.iter().cloned());
        Ok(used)
    }

    /// 数据库与图片目录是不是一套。用户手工换过数据库时，多数封面会对不上，这时不能清理。
    ///
    /// 只数放了一段时间的封面：打开页面会把缺的封面补回来，刚补的不能证明两者是一套。
    fn describes(&self, covers: &[Entry]) -> bool {
        let settled = covers.iter().filter(|entry| is_settled(entry));
        let present = settled.filter(|entry| self.covers.contains(&entry.key));
        !self.covers.is_empty() && present.count() * 2 >= self.covers.len()
    }
}
