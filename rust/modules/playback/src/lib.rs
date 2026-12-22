//! 播放：直接播放、转码流、媒体目录里的文件，以及外部播放器用的播放列表。

#![forbid(unsafe_code)]

mod file;
mod module;
mod playlist;
mod range;
mod transcode;

pub use module::Playback;
