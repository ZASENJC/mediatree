//! `mt-gateway`: the frozen allowlist, four auth levels, `X-MT-*` injection, the UDS
//! reverse proxy, SPA fallback, CORS, static files and `/modules/*` (task card C5).
//!
//! # The shape of a request
//!
//! ```text
//! client ──▶ layering (`service`) ──▶ module over UDS
//!             │
//!             ├─ 1. SPA fallback      outermost  (spec section 2)
//!             ├─ 2. CORS                         (answers preflights itself)
//!             ├─ 3. auth + static + proxy        (the frozen allowlist)
//!             └─ 4. gzip                        (inside CORS, so the encoded body is
//!                                                what gets the CORS headers)
//! ```
//!
//! The order is not a style choice. It is `SPA → CORS → Auth` because Starlette's
//! `add_middleware` prepends and `build_middleware_stack` wraps with `reversed()`, so
//! the *last* registration is the *outermost* layer (spec section 2.2). Two measured
//! consequences are reproduced deliberately:
//!
//! * a preflight never reaches Auth, so an unauthenticated cross-origin `OPTIONS` is
//!   `200 OK` rather than `401`;
//! * a response the SPA rewrites has **no** CORS headers (DIFF-069), because CORS had
//!   already finished with the inner response.
//!
//! In `tower`/`axum` the layer added *first* is the outermost, the opposite of
//! Starlette, so [`service::build_router`] assembles them in reverse. `tests/ordering.rs`
//! asserts the behaviour rather than trusting this comment.
//!
//! # What this crate does not do
//!
//! * No protocol conversion (ADR-007): the module receives the original method, target,
//!   headers and body over a Unix socket.
//! * No database (red line 3): `/api/health` reports the storage module's readiness,
//!   read over `GET /internal/ready`.
//! * No background state beyond the handles on [`Gateway`]: the routing snapshot, the
//!   auth snapshot and the download-token map.

#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rust_2018_idioms)]

pub mod allowlist;
pub mod auth;
pub mod basic;
pub mod compression;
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
pub use gateway::{AuthConfig, Gateway, GatewayConfig};
pub use service::{build_router, GatewayState};

/// The crate version, so a log line can name the gateway build.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
