//! 数据库和封面一起换，要么都成功，要么都还原。
//!
//! 封面先换进去并记日志，然后换库；数据库换成功就是提交，没换成就还原封面。
//! 在任何一步中断，下次启动都按日志和 storaged 留下的文件判断该继续哪一边。

use std::sync::Arc;
use std::time::Duration;

use sdk::web::blocking;
use sdk::{ClientError, EventType};
use serde_json::json;
use tokio::sync::OwnedMutexGuard;
use tokio::time::{sleep, timeout};

use crate::admin::Restored;
use crate::candidate::{prepare, roll_back, Prepared};
use crate::refusal::Refusal;
use crate::restore::Source;
use crate::staging::{Journal, Kept, Staging};
use crate::{admin, removed, Backup};

pub const PATIENCE: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(200);
const RETRY: Duration = Duration::from_secs(5);

type Turn = OwnedMutexGuard<()>;

/// 没有等到回答的恢复是怎样结束的。
enum Settled {
    Restored(Restored),
    PutBack,
    Unknown,
}

impl Backup {
    /// 快照与恢复互斥，同一时间只做一个。
    pub(crate) async fn take_turn(&self) -> Result<Turn, Refusal> {
        timeout(self.patience, Arc::clone(&self.turn).lock_owned())
            .await
            .map_err(|_| Refusal::new(503, "正在备份或恢复，请稍后再试"))
    }

    /// 恢复 `source`。`staging` 是它所在的暂存区。
    ///
    /// 在独立任务里执行：客户端断开时也会做完。
    pub(crate) async fn restore(
        self: &Arc<Self>,
        source: Source,
        staging: Option<Staging>,
    ) -> Result<Restored, Refusal> {
        let turn = self.take_turn().await?;
        let work = tokio::spawn(Arc::clone(self).swap(turn, source, staging));
        work.await.unwrap_or_else(|error| {
            tracing::error!(%error, "a restore stopped unexpectedly");
            Err(Refusal::new(500, "恢复失败，请查看日志"))
        })
    }

    async fn swap(
        self: Arc<Self>,
        turn: Turn,
        source: Source,
        staging: Option<Staging>,
    ) -> Result<Restored, Refusal> {
        let module = Arc::clone(&self);
        let prepared = blocking(move || {
            let (paths, swaps) = (&module.paths, &module.swaps);
            prepare(source, staging, paths, module.limits, swaps)
        });
        let Prepared { database, staging } = prepared.await?;
        let Some(database) = database else {
            return blocking(move || staging.discard())
                .await
                .map(|()| Restored::default())
                .map_err(|error| Refusal::io("恢复", &error));
        };
        let refusal = match self.admin.restore(&database).await {
            Ok(restored) => {
                self.complete(staging, &restored).await;
                return Ok(restored);
            }
            Err(refusal) => refusal,
        };
        let patience = self.patience;
        let settled = tokio::spawn(async move {
            let _turn = turn;
            self.settle(staging).await
        });
        match timeout(patience, settled).await {
            Ok(Ok(Settled::Restored(restored))) => Ok(restored),
            Ok(Ok(Settled::PutBack)) => Err(refusal),
            _ => Err(Refusal::new(
                503,
                "存储服务中断，恢复结果还不能确定。存储服务恢复后会自动完成或还原，请稍后刷新页面核对",
            )),
        }
    }

    /// 处理上一个进程留下的恢复。
    pub(crate) async fn resume(self: Arc<Self>, _turn: Turn, leftovers: Vec<Staging>) {
        for staging in leftovers {
            tracing::info!("settling an interrupted restore");
            self.settle(staging).await;
        }
    }

    /// 等 storaged 了结这次恢复，然后跟随它的结果。
    async fn settle(self: &Arc<Self>, staging: Staging) -> Settled {
        // 命令可能还在路上，拿走候选库它就不会再开始。
        for database in [staging.upload("db"), staging.contents().join("browser.db")] {
            let _ = std::fs::remove_file(database);
        }
        loop {
            sleep(POLL).await;
            if !admin::restore_unfinished(&self.paths.database) {
                break;
            }
        }
        let restored = match (staging.journal(), Kept::look(&self.paths.database)) {
            (Ok(Journal::Restored), _) => Restored::default(),
            (Ok(Journal::Applying { before, added }), Ok(now)) => match before.restored(now) {
                Some(restored) => restored,
                None => {
                    tracing::warn!("the database was not replaced; putting the covers back");
                    let paths = self.paths.clone();
                    blocking(move || roll_back(staging, &added, &paths)).await;
                    return Settled::PutBack;
                }
            },
            (Err(error), _) | (_, Err(error)) => {
                tracing::error!(%error, "cannot tell how a restore ended; its files are kept");
                return Settled::Unknown;
            }
        };
        self.complete(staging, &restored).await;
        Settled::Restored(restored)
    }

    /// 数据库已经换好：记下来，然后通知其他模块。
    async fn complete(self: &Arc<Self>, mut staging: Staging, restored: &Restored) {
        tracing::info!(?restored, "the database was restored");
        let data = self.paths.data.clone();
        let staging = blocking(move || {
            // 写不进去也没关系，原来的日志同样能认出已经换成功。
            if let Err(error) = staging.write(&Journal::Restored) {
                tracing::warn!(%error, "cannot record that a restore is complete");
            }
            if let Err(error) = removed::keep_replaced(&staging, &data) {
                tracing::warn!(%error, "cannot keep the replaced records of removed movies");
            }
            staging
        })
        .await;
        if !self.announce().await {
            let module = Arc::clone(self);
            tokio::spawn(async move {
                while !module.announce().await {
                    sleep(RETRY).await;
                }
                close(staging).await;
            });
            return;
        }
        close(staging).await;
    }

    /// 旧的影片 ID、租约和缓存都已作废。返回是否不用再试。
    async fn announce(&self) -> bool {
        let events = self.platform.events();
        let kind = EventType::DatabaseRestored;
        match events.publish(kind, "global", json!({})).await {
            Ok(_) | Err(ClientError::NoHostSocket) => true,
            Err(error) => {
                tracing::warn!(%error, "cannot announce a restore yet");
                false
            }
        }
    }
}

/// 通知送达之后才能删除日志，否则中断时会漏掉通知。
async fn close(staging: Staging) {
    if let Err(error) = blocking(move || staging.discard()).await {
        tracing::warn!(%error, "a finished restore is announced again at the next start");
    }
}
