//! 有 NFO、来源里却查不到的影片不会每次扫描都重新找（DIFF-130）。
//!
//! 记在任务的续跑位置里，下一个任务从上一个那里接过来。

use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::time::{SystemTime, UNIX_EPOCH};

use sdk::TaskQuery;
use serde::{Deserialize, Serialize};

use crate::checkpoint::Checkpoint;
use crate::library::KIND;
use crate::module::Metadata;
use crate::resolve::Subject;

/// 新片可能过几天才被来源收录。
const RETRY_DAYS: u64 = 7;
/// 失败得早的任务没有留下记录，往前多看几个。
const LOOK_BACK: u32 = 10;

/// 没有找到的影片，和当时凭什么找的。
pub type Missing = BTreeMap<i64, Search>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Search {
    clues: u64,
    day: u64,
}

impl Search {
    /// 今天用这些线索找 `subject`。
    pub fn today(subject: &Subject, chain: &[String]) -> Self {
        let mut hasher = DefaultHasher::new();
        let Subject {
            search_name, names, ..
        } = subject;
        (search_name, names, &subject.local.id, chain).hash(&mut hasher);
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        Self {
            clues: hasher.finish(),
            day: now.unwrap_or_default().as_secs() / 86_400,
        }
    }

    /// 用同样的线索最近才找过，再找也不会有。
    #[must_use]
    pub fn repeats(&self, earlier: &Self) -> bool {
        self.clues == earlier.clues && self.day < earlier.day + RETRY_DAYS
    }
}

impl Metadata {
    /// 媒体库上一次刮削没有找到的影片。
    pub(crate) async fn last_missing(&self, library: &str, task: &str) -> Missing {
        let query = TaskQuery {
            kind: Some(KIND.to_owned()),
            scope: Some(format!("library:{library}")),
            limit: Some(LOOK_BACK),
            ..TaskQuery::default()
        };
        let tasks = self.platform.tasks().list(&query).await;
        let tasks = tasks.unwrap_or_else(|error| {
            tracing::warn!(library, %error, "读不到以前的刮削记录");
            Vec::new()
        });
        let earlier = tasks.into_iter().filter(|earlier| earlier.id != task);
        let mut saved = earlier.filter_map(|task| {
            serde_json::from_value::<Option<Checkpoint>>(task.checkpoint).ok()?
        });
        saved.next().unwrap_or_default().missing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // DIFF-130
    #[test]
    fn diff_130_a_search_is_repeated_after_a_week() {
        let search = |clues, day| Search { clues, day };
        let earlier = search(1, 100);
        assert!(search(1, 100).repeats(&earlier));
        assert!(search(1, 106).repeats(&earlier));
        assert!(!search(1, 107).repeats(&earlier));
        assert!(!search(2, 100).repeats(&earlier));
    }
}
