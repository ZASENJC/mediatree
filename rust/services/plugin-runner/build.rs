//! Rebuilds the bindings when the WIT file changes.
//!
//! `wit-bindgen`'s `bindgen!` macro already emits a `rerun-if-changed` for the
//! `.wit` it parses, but the file lives outside this crate
//! (`rust/plugins/wit/`) and is owned by the contract owner, so an explicit
//! rebuild rule keeps a contract change from being silently cached.

fn main() {
    println!("cargo:rerun-if-changed=../../plugins/wit/mediatree-scraper.wit");
    println!("cargo:rerun-if-changed=build.rs");
}
