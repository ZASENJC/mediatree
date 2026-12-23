//! 元数据：自动刮削、手动刮削、刮削插件管理和 TMDB 只读接口。

#![forbid(unsafe_code)]

mod artwork;
mod builtin;
mod checkpoint;
mod episodes;
mod fields;
mod fill;
mod gate;
mod library;
mod loose;
mod manual;
mod manual_folder;
mod missing;
mod module;
mod nfo;
mod outage;
mod package;
mod passthrough;
mod plugin;
mod plugin_host;
mod plugins_admin;
mod recheck;
mod resolve;
mod scrapers;
mod search;
mod targets;
mod write;

pub use module::Metadata;
