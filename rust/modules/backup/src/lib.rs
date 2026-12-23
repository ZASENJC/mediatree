//! 备份、恢复与自动备份。

#![forbid(unsafe_code)]

mod admin;
mod archive;
mod artwork;
mod candidate;
mod download;
mod files;
mod module;
mod refusal;
mod removed;
mod restore;
mod schedule;
mod snapshot;
mod space;
mod staging;
mod swap;
mod upload;

pub use module::Backup;
