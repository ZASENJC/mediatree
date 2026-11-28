//! `mt-gateway`: the frozen allowlist, four auth levels, `X-MT-*` injection, the UDS
//! reverse proxy, SPA fallback, CORS, static files and `/modules/*` (task card C5).
//!
//! # The shape of a request
//!
//! [`service::build_router`] short-circuits CORS preflight before auth. It dispatches all
//! other requests once, evaluates the SPA fallback on the resulting status, then negotiates
//! the representation of the final resource. The emitted HTML, regular responses and errors
//! get their own representation metadata. Simple CORS applies to ordinary responses;
//! rewritten SPA pages omit CORS headers as required by DIFF-069.
//!
//! Tests in `spa_cors.rs` and `final_representation.rs` cover these observable combinations.
//!
//! # What this crate does not do
//!
//! * No protocol conversion (ADR-007): the module receives the original method, target,
//!   headers and body over a Unix socket.
//! * No database (red line 3): `/api/health` reports the storage module's readiness,
//!   read over `GET /internal/ready`.
//! * Per-request I/O can finish either direction first. After response completion an
//!   outstanding upload retains its body, UDS and original deadline; it is also cancelled
//!   on disposal of the real client connection. No upstream socket is pooled across requests.

#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rust_2018_idioms)]

pub mod allowlist;
pub mod auth;
pub mod basic;
pub mod compression;
pub mod connection;
pub mod cors;
pub mod download;
pub mod gateway;
pub mod headers;
pub mod local;
pub mod paths;
pub mod proxy;
pub mod routing;
pub mod service;
pub mod spa;
pub mod static_files;
pub mod timeouts;

pub use allowlist::{classify, matching_predicate, Predicate, Verdict};
pub use connection::ConnectionClosed;
pub use gateway::{AuthConfig, Gateway, GatewayConfig};
pub use service::{build_router, GatewayState};

/// The crate version, so a log line can name the gateway build.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
