//! 由 WIT 生成的组件绑定。生成代码需要 `unsafe`，手写代码不允许。

#![allow(unsafe_code)]

wit_bindgen::generate!({
    path: "../wit/mediatree-scraper.wit",
    world: "scraper-plugin",
    pub_export_macro: true,
});
