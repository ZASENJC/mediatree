//! The generated `mediatree:scraper@1` component bindings (wasm32 only).
//!
//! # Why the generated code needs its own `allow(unsafe_code)`
//!
//! `wit_bindgen::generate!` and `export!` emit `unsafe extern "C"` trampolines and
//! `#[export_name]` symbols. `#![forbid(unsafe_code)]` cannot be lifted for a single
//! item (`forbid` beats `allow`), which is why this crate is shaped the same way as
//! E6's reference component (`rust/plugins/examples/hello-scraper`):
//!
//! * the crate root declares **`#![deny(unsafe_code)]`** - every hand-written line is
//!   still checked, and adding `unsafe` anywhere else is a compile error;
//! * this generated module carries one **`#[allow(unsafe_code)]`**, so the plugin
//!   author cannot put unsafe code there either - only the macro expansion can.
//!
//! `xtask check-owners` (red line 6) asks for `#![forbid(unsafe_code)]` in module and
//! plugin crate roots. This crate is a **separate workspace root** (the same shape E6's
//! example and A10's contract-harness use), so it is not one of the members that check
//! inspects; the trade-off is written down here rather than left implicit, and the
//! `deny` keeps the intent: no `unsafe` outside the generated block.
//!
//! # The WIT
//!
//! `path = "wit/mediatree-scraper.wit"` is a **verbatim copy** of the contract owner's
//! `rust/plugins/wit/mediatree-scraper.wit` (E6 landed it on `rust-refactor`). The copy
//! exists because E8 may not modify that directory while `path` must resolve inside the
//! crate. `tests/wit_is_current.rs` fails when the two files differ, and `README.md`
//! records the one-line refresh command.

wit_bindgen::generate!({
    path: "wit/mediatree-scraper.wit",
    world: "scraper-plugin",
});
