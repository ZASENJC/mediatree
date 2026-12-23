//! `data/updates/status.json`：更新进度，重启之后仍然能看到结果。

use std::io;
use std::path::PathBuf;
use std::time::SystemTime;

use mt_fs::Root;
use serde::{Deserialize, Serialize};

use crate::packages::Packages;
use crate::version::{bare, Weight};

pub const APP_PACKAGE: &str = "app-package";
pub const DOCKER_IMAGE: &str = "docker-image";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Status {
    pub status: String,
    pub version: String,
    pub downloaded: u64,
    pub total: u64,
    pub message: String,
    pub update_type: String,
    pub logs: Vec<String>,
    pub can_rollback: bool,
    pub rollback_version: String,
    /// 有上一个版本却不能换回去的原因，直接给用户看（DIFF-142）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rollback_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<u64>,
    /// 失败时正在运行的版本，只在它不低于所选版本时记录。只要它没有变，就不能凭
    /// “当前版本不低于所选版本”认为更新已经完成。不发给页面。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub still_running: Option<String>,
}

/// 一次状态变化。`logs` 为 `None` 时保留原来的日志。
#[derive(Debug, Clone, Default)]
pub struct Change<'a> {
    pub status: &'a str,
    pub version: &'a str,
    pub progress: (u64, u64),
    pub message: &'a str,
    /// 空值表示不变。
    pub update_type: &'a str,
    pub logs: Option<Vec<String>>,
}

#[derive(Debug, Clone)]
pub struct Board {
    pub packages: Packages,
    /// 用户看到的当前版本，本进程运行期间不变。
    pub running: String,
}

impl Board {
    fn file(&self) -> PathBuf {
        self.packages.updates.join("status.json")
    }

    /// 没有记录或记录损坏时为 `None`。
    pub fn read(&self) -> Option<Status> {
        let mut status: Status = serde_json::from_slice(&std::fs::read(self.file()).ok()?).ok()?;
        (status.can_rollback, status.rollback_version) = self.rollback(&status.status);
        status.rollback_note = self.packages.rollback_note();
        Some(status)
    }

    /// 回滚目标和它的版本号。host 退回镜像版本之后，`previous` 指的可能就是正在运行的版本。
    pub fn rollback_target(&self) -> Option<(String, String)> {
        let target = self.packages.rollback_target();
        target.filter(|(_, version)| bare(version) != self.running)
    }

    /// 准备重启时，报告的是重启之后能换回的版本，也就是现在运行的这个。
    fn rollback(&self, status: &str) -> (bool, String) {
        let target = match status {
            "restarting" => self.packages.rollback_target(),
            _ => self.rollback_target(),
        };
        let version = target.map(|(_, version)| version);
        (version.is_some(), version.unwrap_or_default())
    }

    /// 状态写不进去不影响更新本身，只记日志。
    pub fn write(&self, change: Change<'_>) -> Status {
        let existing = self.read().unwrap_or_default();
        let (can_rollback, rollback_version) = self.rollback(change.status);
        let update_type = if change.update_type.is_empty() {
            existing.update_type
        } else {
            change.update_type.to_owned()
        };
        let not_older = Weight::of(&self.running) >= Weight::of(change.version);
        let still_running = change.status == "error" && !change.version.is_empty() && not_older;
        let status = Status {
            status: change.status.to_owned(),
            version: change.version.to_owned(),
            downloaded: change.progress.0,
            total: change.progress.1,
            message: change.message.to_owned(),
            update_type,
            logs: match change.logs {
                _ if change.status == "idle" => Vec::new(),
                Some(logs) => logs,
                None => existing.logs,
            },
            can_rollback,
            rollback_version,
            rollback_note: self.packages.rollback_note(),
            updated_at: SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_secs())
                .ok(),
            still_running: still_running.then(|| self.running.clone()),
        };
        if let Err(error) = self.save(&status) {
            tracing::warn!(%error, "cannot save the update status");
        }
        status
    }

    fn save(&self, status: &Status) -> io::Result<()> {
        self.packages.prepare()?;
        let root = Root::new(&self.packages.updates).map_err(io::Error::other)?;
        let target = root
            .resolve_for_create("status.json")
            .map_err(io::Error::other)?;
        mt_fs::write_atomic_with(&target, 0o644, |file| {
            io::Write::write_all(file, &serde_json::to_vec(status)?)
        })
    }
}
