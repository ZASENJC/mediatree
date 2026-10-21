//! Generated bindings for the `scraper-plugin` world.
//!
//! The WIT file is the contract (`rust/plugins/wit/mediatree-scraper.wit`,
//! owned by the contract owner). `bindgen!` produces the `Guest` trait this crate
//! implements plus the `host` import module it may call.

wit_bindgen::generate!({
    path: "../../../plugins/wit/mediatree-scraper.wit",
    world: "scraper-plugin",
});
