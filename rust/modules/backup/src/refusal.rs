use std::io;

use sdk::web::Failure;

/// 操作没有完成的原因，`message` 直接给用户看。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    status: u16,
    message: String,
}

impl Refusal {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    /// `action` 是没做成的事，例如“备份”。细节只进日志。
    pub fn io(action: &str, error: &io::Error) -> Self {
        tracing::error!(%error, action, "a file operation failed");
        match error.kind() {
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => {
                Self::new(507, format!("磁盘空间不足，{action}未完成"))
            }
            io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => {
                Self::new(500, format!("数据目录不可写，{action}未完成"))
            }
            _ => Self::new(500, format!("{action}失败，请查看日志")),
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl From<Refusal> for Failure {
    fn from(refusal: Refusal) -> Self {
        Failure::text(refusal.status, refusal.message)
    }
}
