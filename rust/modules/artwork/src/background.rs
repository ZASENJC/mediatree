use std::sync::Arc;

use contracts::events::{PlaybackProgressSavedData, ScanCompletedData};
use mt_store::queries::watcher::registered_libraries;
use sdk::{CommandName, EventEnvelope, EventType};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;
use storage_api::args::SetCoverLocal;

use crate::download::FetchError;
use crate::files::Shelf;
use crate::read::uses_snapshot;
use crate::Artwork;

/// `metadata.applied` 的内容。
#[derive(Deserialize)]
struct Applied {
    media_root: String,
    movie_ids: Vec<i64>,
    cover_remote: String,
}

impl Artwork {
    /// 下载刮削到的封面，再写回影片。
    ///
    /// 逐个处理：处理完才提交事件，积压留在事件日志里，进程被杀后从断点继续；
    /// 重复收到时文件已经存在，不会再下载。
    pub async fn metadata_applied(&self, event: EventEnvelope) -> Result<(), String> {
        let Some(applied) = parse::<Applied>(event) else {
            return Ok(());
        };
        if applied.cover_remote.is_empty() || applied.movie_ids.is_empty() {
            return Ok(());
        }
        let stopping = self.platform.handle();
        let stored = tokio::select! {
            () = stopping.stopping() => return Err("the module is stopping".to_owned()),
            stored = self.downloads.store(Shelf::Covers, &applied.cover_remote) => stored,
        };
        let cover_local = match stored {
            Ok(key) => key,
            Err(FetchError::Store(reason)) => return Err(reason),
            Err(error) => {
                // 与 Python 相同：不影响已经写入的资料，等下次刮削再试。
                tracing::warn!(media_root = %applied.media_root, %error, "没有取到封面");
                return Ok(());
            }
        };
        let args = SetCoverLocal {
            media_root: applied.media_root,
            movie_ids: applied.movie_ids,
            cover_remote: applied.cover_remote,
            cover_local,
        };
        let storage = self.platform.storage();
        let command = CommandName::ArtworkSetCoverLocal.as_str();
        let written = storage.command(command, args).await;
        written.map(drop).map_err(|error| error.to_string())
    }

    pub fn progress_saved(&self, event: EventEnvelope) -> Result<(), String> {
        if let Some(saved) = parse::<PlaybackProgressSavedData>(event) {
            if !saved.played {
                self.snapshots.request(saved.movie_id, saved.position);
            }
        }
        Ok(())
    }

    /// 逐个截取续播画面，直到进程退出。
    pub async fn take_snapshots(self: Arc<Self>) {
        loop {
            let (movie_id, position) = self.snapshots.next().await;
            let movie = match self.movie(movie_id).await {
                Ok(movie) => movie.filter(uses_snapshot),
                Err(_) => continue,
            };
            if let Some(movie) = movie {
                let wanted = || self.snapshots.is_wanted(movie_id);
                self.stills.snapshot(&movie, position, wanted).await;
            }
        }
    }

    /// 扫描完成后清理没有影片使用的图片；恢复备份后先停下，等全部媒体库重新扫描。
    pub async fn library_changed(self: Arc<Self>, event: EventEnvelope) -> Result<(), String> {
        if event.kind == EventType::DatabaseRestored {
            self.snapshots.clear();
            return self
                .cleanup
                .pause()
                .await
                .map_err(|error| error.to_string());
        }
        let Some(scan) = parse::<ScanCompletedData>(event) else {
            return Ok(());
        };
        // 有媒体库离线时，“没有影片使用”的判断不可靠。
        if scan.cleanup_skipped.is_some() {
            return Ok(());
        }
        let libraries = self
            .database
            .read(|store| registered_libraries(store.connection()))
            .await
            .map_err(|error| error.to_string())?;
        let enabled = libraries.into_iter().filter(|library| library.enabled);
        let enabled: Vec<String> = enabled.map(|library| library.media_root).collect();
        let due = self.cleanup.scanned(scan.media_root, enabled).await;
        if due.map_err(|error| error.to_string())? {
            tokio::spawn(async move { self.cleanup.run(&self.database).await });
        }
        Ok(())
    }
}

/// 内容不符合约定的事件重试也没用，记日志后跳过。
fn parse<T: DeserializeOwned>(event: EventEnvelope) -> Option<T> {
    let kind = event.kind;
    serde_json::from_value(Value::Object(event.data))
        .inspect_err(|error| tracing::error!(%kind, %error, "事件内容无法识别"))
        .ok()
}
