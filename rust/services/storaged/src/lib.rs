//! storaged: the only process that writes `data/browser.db`.
//!
//! See `README.md` for the rules a change to this crate has to keep.

#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rust_2018_idioms)]

mod admin;
pub mod auth;
pub mod commands;
pub mod error;
pub mod http;
pub mod lease;
pub mod log;
pub mod removed;
pub mod service;
pub mod writer;

pub use error::StoragedError;
pub use service::{Service, ServiceConfig};
pub use storage_api::ErrorCode;
pub use writer::Writer;

/// The catalog database file name.
pub const DATABASE_FILE: &str = "browser.db";
