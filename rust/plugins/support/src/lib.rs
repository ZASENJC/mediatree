//! 刮削插件共用的代码：WIT 边界、与 Python 一致的 JSON、HTML 反转义。

#![deny(unsafe_code)]

#[cfg(target_arch = "wasm32")]
#[doc(hidden)]
pub mod bindings;
#[cfg(target_arch = "wasm32")]
#[doc(hidden)]
pub mod component;
pub mod error;
pub mod html;
mod html_entities;
pub mod json;
pub mod types;

/// 把实现了 [`types::Scraper`] 的类型导出为 `mediatree:scraper@1` 组件，其他平台上不生成代码。
#[macro_export]
macro_rules! export_scraper {
    ($scraper:ty) => {
        #[cfg(target_arch = "wasm32")]
        mod component_export {
            type Component = $crate::component::Component<$scraper>;
            $crate::bindings::export!(Component with_types_in $crate::bindings);
        }
    };
}
