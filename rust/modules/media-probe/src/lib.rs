//! 媒体信息探测：`/api/media-info`，以及给其他模块用的 `media.probe@1`。

#![forbid(unsafe_code)]

mod cache;
mod module;
mod probe;

pub use module::MediaProbe;
