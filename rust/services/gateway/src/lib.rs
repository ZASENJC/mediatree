//! `mt-gateway`: the only process that is reachable from outside.
//!
//! It checks who is asking, serves the pages, answers the account routes itself and forwards
//! everything else unchanged to the module that owns the route.

#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rust_2018_idioms)]

pub mod allowlist;
pub mod auth;
pub mod basic;
pub mod client;
pub mod compression;
pub mod connection;
pub mod cors;
mod credentials;
mod damage;
pub mod download;
pub mod gateway;
pub mod headers;
pub mod local;
pub mod paths;
pub mod platform;
pub mod proxy;
pub mod routing;
pub mod server;
pub mod service;
pub mod spa;
pub mod static_files;
pub mod throttle;
pub mod timeouts;

pub use allowlist::{classify, matching_predicate, Predicate, Verdict};
pub use connection::ConnectionClosed;
pub use gateway::{AuthConfig, AuthPhase, Gateway, GatewayConfig};
pub use service::{build_router, GatewayState};

/// The crate version, so a log line can name the gateway build.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
