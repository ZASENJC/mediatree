//! MediaTree 的 TMDB 刮削插件，约束见 README。

#![deny(unsafe_code)]

#[cfg(target_arch = "wasm32")]
mod bindings;
#[cfg(target_arch = "wasm32")]
mod component;

pub mod api;
pub mod detail;
pub mod extras;
pub mod fields;
pub mod ids;
pub mod json;
pub mod naming;
pub mod plugin;
pub mod resolve;
pub mod season;
pub mod types;
