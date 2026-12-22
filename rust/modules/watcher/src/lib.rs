//! Watches media libraries and reports what changed; scanning is up to the scan module.

#![forbid(unsafe_code)]

mod library;
mod options;
mod service;
mod tree;
mod wake;

pub use service::Watcher;
