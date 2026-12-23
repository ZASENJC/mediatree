//! 检查更新、应用包更新与完整镜像更新。设计见 `README.md`。

#![forbid(unsafe_code)]

mod docker;
mod dockerhub;
mod download;
mod handlers;
mod install;
mod module;
mod packages;
mod redact;
mod refusal;
mod releases;
mod remote;
mod signature;
mod status;
mod version;

pub use module::{Environment, Updater};
pub use version::Locations;

#[cfg(test)]
mod tests;
