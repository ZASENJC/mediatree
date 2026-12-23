//! 启动 ffprobe、ffmpeg、docker 等外部进程。用法与回收规则见 README。

#![forbid(unsafe_code)]

mod group;
mod output;
mod pool;
mod spec;

pub use output::{Exit, Output, Running, TruncatedStderr};
pub use pool::{run, Pool};
pub use spec::{ProcError, Spec, Timeouts};

pub use group::TERM_GRACE;
