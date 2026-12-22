//! 字幕：内嵌与外挂字幕的查找、转换，以及渲染字幕用的字体。

#![forbid(unsafe_code)]

mod budget;
mod convert;
mod encoding;
mod external;
mod family;
mod font_routes;
mod fonts;
mod module;
mod webvtt;

pub use module::Subtitles;
