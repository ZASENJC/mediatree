//! 完整镜像更新。

mod container;
mod networks;
mod options;
mod replay;
mod script;
mod update;

use container::Container;
use networks::connects;
use options::Options;
use replay::{create_command, image, manual_command};
use script::{compose, swap, LOG_MOUNT};
pub use update::Docker;

#[cfg(test)]
mod real;
#[cfg(test)]
mod tests;
