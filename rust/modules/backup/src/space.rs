use std::io;
use std::path::Path;

use crate::refusal::Refusal;

/// 留给正在使用的数据库和日志，备份与恢复都不能把它用掉。
pub const RESERVE: u64 = 64 * 1024 * 1024;

/// `directory` 所在磁盘还能用多少字节，已扣除 [`RESERVE`]。
pub fn budget(directory: &Path) -> io::Result<u64> {
    let stat = rustix::fs::statvfs(directory)?;
    let available = stat.f_bavail.saturating_mul(stat.f_frsize);
    Ok(available.saturating_sub(RESERVE))
}

/// 确认 `directory` 所在磁盘放得下 `needed` 字节。
pub fn ensure(directory: &Path, needed: u64, action: &str) -> Result<(), Refusal> {
    let budget = budget(directory).map_err(|error| Refusal::io(action, &error))?;
    if needed <= budget {
        return Ok(());
    }
    tracing::warn!(needed, budget, action, "not enough disk space");
    Err(Refusal::new(
        507,
        format!(
            "磁盘剩余空间不足，无法{action}：需要约 {}，可用 {}",
            megabytes(needed),
            megabytes(budget)
        ),
    ))
}

pub fn megabytes(bytes: u64) -> String {
    format!("{} MB", bytes.div_ceil(1024 * 1024))
}
