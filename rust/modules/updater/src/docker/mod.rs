//! 完整镜像更新。

mod container;
mod networks;
mod options;
mod outcome;
mod replay;
mod script;
mod update;

use container::Container;
use networks::connects;
use options::Options;
pub use outcome::Outcome;
use replay::{create_command, image, manual_command};
use script::{compose, swap, LOG_MOUNT};
pub use update::Docker;

#[cfg(test)]
mod real;
#[cfg(test)]
mod swap_tests;
#[cfg(test)]
mod tests;
