//! MediaTree 的 Javdatabase 刮削插件，约束见 README。
//!
//! JSON、宿主接口、WIT 边界和 HTML 反转义与另外两个插件相同，直接引用它们的源文件。

#![deny(unsafe_code)]

#[cfg(target_arch = "wasm32")]
#[path = "../../tmdb/src/bindings.rs"]
mod bindings;
#[cfg(target_arch = "wasm32")]
#[path = "../../tmdb/src/component.rs"]
mod component;
#[path = "../../bangumi/src/html_entities.rs"]
mod html_entities;

pub mod fields;
#[path = "../../bangumi/src/html.rs"]
pub mod html;
#[path = "../../tmdb/src/json.rs"]
pub mod json;
pub mod page;
pub mod plugin;
pub mod site;
#[path = "../../tmdb/src/types.rs"]
pub mod types;
