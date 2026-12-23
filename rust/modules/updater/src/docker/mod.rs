//! 完整镜像更新。

mod container;
mod replay;
mod script;
mod update;

use container::Container;
use replay::{image, run_command};
use script::{compose, swap, LOG_MOUNT};
pub use update::Docker;

#[cfg(test)]
mod tests;
