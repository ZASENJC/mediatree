//! Host bindings generated from `rust/plugins/wit/mediatree-scraper.wit`.

wasmtime::component::bindgen!({
    path: "../../plugins/wit/mediatree-scraper.wit",
    world: "scraper-plugin",
    imports: { default: async },
    exports: { default: async },
});

pub use mediatree::scraper::{host, types};
