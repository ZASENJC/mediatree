//! 元数据：自动刮削、手动刮削、刮削插件管理和 TMDB 只读接口。

#![forbid(unsafe_code)]

mod artwork;
mod episodes;
mod fields;
mod fill;
mod gate;
mod library;
mod manual;
mod manual_folder;
mod module;
mod outage;
mod plugin;
mod resolve;
mod scrapers;
mod search;
mod settled;
mod targets;
mod write;

pub use module::Metadata;
