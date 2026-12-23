//! `data/updates/docker-update.result`：助手容器做到了哪一步。
//!
//! 第一行是下面的一个词，后面是给用户看的原因。写它的是被替换的版本，读它的可能是新版本，
//! 所以格式不能再改。等待期间助手容器一直更新它的修改时间。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

const FILE: &str = "docker-update.result";
const DONE: &str = "done";
const ROLLED_BACK: &str = "rolled back";
/// 修改时间连续这么多次没有变，说明助手容器已经不在了，不会再有结果。
const SILENT_ROUNDS: u32 = 30;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// 新容器还没有确认可用，仍可能换回旧容器。
    Watching,
    Done,
    /// 已经换回旧容器，原因可能是空的。
    RolledBack(String),
}

impl Outcome {
    /// 没有这个文件时为 `None`：没有更新过，或者是不写它的旧版本在更新。
    pub fn read(updates: &Path) -> Option<Self> {
        let text = fs::read(file(updates)).ok()?;
        let text = String::from_utf8_lossy(&text);
        let (word, reason) = text.split_once('\n').unwrap_or((&text, ""));
        Some(match word {
            DONE => Self::Done,
            ROLLED_BACK => {
                let words: Vec<_> = reason.split_whitespace().collect();
                Self::RolledBack(words.join(" "))
            }
            _ => Self::Watching,
        })
    }

    /// 等助手容器给出结果，每隔 `pause` 看一次。
    pub async fn wait(updates: &Path, pause: Duration) -> Self {
        let modified = || fs::metadata(file(updates)).and_then(|found| found.modified());
        let (mut last, mut silent) = (modified().ok(), 0);
        while silent < SILENT_ROUNDS {
            match Self::read(updates) {
                Some(Self::Watching) => {}
                Some(outcome) => return outcome,
                None => break,
            }
            tokio::time::sleep(pause).await;
            let now = modified().ok();
            silent = if now == last { silent + 1 } else { 0 };
            last = now;
        }
        // 没有人再来换回旧容器，新容器就是结果。
        tracing::warn!("the helper container has gone without a result");
        Self::Done
    }

    /// 已经告诉用户的结果不再需要。
    pub fn forget(updates: &Path) {
        if let Err(error) = fs::remove_file(file(updates)) {
            tracing::warn!(%error, "cannot remove the result of an update");
        }
    }
}

fn file(updates: &Path) -> PathBuf {
    updates.join(FILE)
}
