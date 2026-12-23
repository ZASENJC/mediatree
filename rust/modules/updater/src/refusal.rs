use std::io;

use mt_net::NetError;
use sdk::web::Failure;

/// 更新没有完成的原因，`message` 直接给用户看。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub status: u16,
    pub message: String,
}

impl Refusal {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    /// 上游不可达或没有正常回答（DIFF-053）。`action` 是没做成的事。
    pub fn upstream(action: &str, error: &NetError) -> Self {
        Self::new(502, format!("{action}失败，请检查网络后重试。{error}"))
    }

    /// `action` 是没做成的事。细节只进日志。
    pub fn io(action: &str, error: &io::Error) -> Self {
        tracing::error!(%error, action, "a file operation failed");
        match error.kind() {
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => {
                Self::new(507, format!("磁盘空间不足，{action}未完成。"))
            }
            io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => {
                Self::new(500, format!("数据目录不可写，{action}未完成。"))
            }
            _ => Self::new(500, format!("{action}失败，请查看日志。")),
        }
    }
}

impl From<Refusal> for Failure {
    fn from(refusal: Refusal) -> Self {
        Failure::text(refusal.status, refusal.message)
    }
}
