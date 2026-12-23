//! Rebuild the component when its WIT or source changes.
//!
//! `wit-bindgen` already tracks the `.wit` it parses, but that file lives outside
//! this crate (`rust/plugins/wit/mediatree-scraper.wit`, owned by the contract
//! owner), so the rebuild rule is stated here explicitly as well.

fn main() {
    println!("cargo:rerun-if-changed=../../../plugins/wit/mediatree-scraper.wit");
    println!("cargo:rerun-if-changed=src/lib.rs");
    println!("cargo:rerun-if-changed=build.rs");
}
