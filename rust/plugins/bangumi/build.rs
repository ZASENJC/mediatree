//! Rebuild the component when the WIT it binds to changes.
//!
//! `wit-bindgen` tracks the `.wit` it parses, but on this branch the file is a
//! verbatim copy of the contract owner's `rust/plugins/wit/mediatree-scraper.wit`
//! (E8 may not modify that directory), so both paths are declared explicitly: a
//! contract change that reaches the copy must rebuild the plugin.

fn main() {
    println!("cargo:rerun-if-changed=wit/mediatree-scraper.wit");
    println!("cargo:rerun-if-changed=../../../plugins/wit/mediatree-scraper.wit");
    println!("cargo:rerun-if-changed=src/bindings.rs");
    println!("cargo:rerun-if-changed=build.rs");
}
