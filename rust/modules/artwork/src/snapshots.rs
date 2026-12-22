use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use tokio::sync::Notify;

/// 收到一个位置后等这么久再截图，其间同一影片只留最新的位置。
const SETTLE: Duration = Duration::from_secs(1);

/// 等待截取的续播画面，每部影片最多一项。
#[derive(Debug, Default)]
pub struct Snapshots {
    waiting: Mutex<Waiting>,
    arrived: Notify,
}

#[derive(Debug, Default)]
struct Waiting {
    positions: HashMap<i64, f64>,
    /// 正在截取的影片。用户重置后清空，截到的画面就不再保存。
    current: Option<i64>,
}

impl Snapshots {
    pub fn request(&self, movie_id: i64, position: f64) {
        sdk::lock(&self.waiting)
            .positions
            .insert(movie_id, position);
        self.arrived.notify_one();
    }

    pub fn forget(&self, movie_id: i64) {
        let mut waiting = sdk::lock(&self.waiting);
        waiting.positions.remove(&movie_id);
        if waiting.current == Some(movie_id) {
            waiting.current = None;
        }
    }

    /// 数据库换掉后影片编号不再可靠，全部作废。
    pub fn clear(&self) {
        *sdk::lock(&self.waiting) = Waiting::default();
    }

    /// 下一部要截取的影片。
    pub async fn next(&self) -> (i64, f64) {
        loop {
            // 先登记等待，再检查，之间到达的请求才不会漏掉。
            let arrived = self.arrived.notified();
            if !sdk::lock(&self.waiting).positions.is_empty() {
                tokio::time::sleep(SETTLE).await;
                if let Some(next) = self.take() {
                    return next;
                }
            }
            arrived.await;
        }
    }

    #[must_use]
    pub fn is_wanted(&self, movie_id: i64) -> bool {
        sdk::lock(&self.waiting).current == Some(movie_id)
    }

    fn take(&self) -> Option<(i64, f64)> {
        let mut waiting = sdk::lock(&self.waiting);
        let movie_id = *waiting.positions.keys().next()?;
        waiting.current = Some(movie_id);
        let position = waiting.positions.remove(&movie_id)?;
        Some((movie_id, position))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn the_latest_position_of_a_movie_wins_and_a_reset_drops_it() {
        let snapshots = Snapshots::default();
        for position in [70.0, 80.0, 90.0] {
            snapshots.request(1, position);
        }
        assert_eq!(snapshots.next().await, (1, 90.0));
        assert!(snapshots.is_wanted(1));
        snapshots.forget(1);
        assert!(!snapshots.is_wanted(1));

        snapshots.request(2, 100.0);
        snapshots.forget(2);
        let nothing = tokio::time::timeout(Duration::from_secs(60), snapshots.next());
        assert!(nothing.await.is_err());
    }
}
