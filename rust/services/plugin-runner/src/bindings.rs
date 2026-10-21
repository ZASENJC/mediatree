//! Generated host bindings for `mediatree:scraper@1`.
//!
//! The WIT file is owned by the contract owner (`rust/plugins/wit/`, 06 red line
//! 1); this crate only consumes it. `bindgen!` generates:
//!
//! * `mediatree::scraper::host::Host` — the trait this crate implements, i.e.
//!   the five capabilities a plugin can reach.
//! * `mediatree::scraper::types::Host` — an empty marker trait (the interface
//!   holds records only, no functions).
//! * `ScraperPlugin` — the world: `add_to_linker` plus the export accessor
//!   `mediatree_scraper_scraper()`, which is where `search` / `detail` /
//!   `resolve` / `episodes` / `extras` are called.
//!
//! Import path note: `bindgen!` resolves `path:` relative to `CARGO_MANIFEST_DIR`
//! (this crate), so `../../plugins/wit/` reaches the workspace's WIT directory.

wasmtime::component::bindgen!({
    path: "../../plugins/wit/mediatree-scraper.wit",
    world: "scraper-plugin",
});

/// The export side (`scraper`), as generated types for the host to call.
pub use exports::mediatree::scraper::scraper as guest_exports;
/// The import side (`host`), re-exported for the runtime module.
pub use mediatree::scraper::host as host_imports;
/// The value types shared by both sides.
pub use mediatree::scraper::types as value_types;

/// The world type, named so call sites do not depend on the generated name.
pub use ScraperPlugin as World;
