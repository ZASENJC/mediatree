//! 备份、恢复与自动备份。

#![forbid(unsafe_code)]

mod admin;
mod archive;
mod download;
mod files;
mod module;
mod refusal;
mod restore;
mod schedule;
mod snapshot;
mod space;
mod staging;
mod upload;

pub use module::Backup;
