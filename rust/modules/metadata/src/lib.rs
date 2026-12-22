//! 元数据：自动刮削、手动刮削、刮削插件管理和 TMDB 只读接口。

#![forbid(unsafe_code)]

mod artwork;
mod episodes;
mod fields;
mod gate;
mod libraries;
mod library;
mod module;
mod plugin;
mod resolve;
mod scrapers;
mod settled;
mod write;

pub use module::Metadata;
