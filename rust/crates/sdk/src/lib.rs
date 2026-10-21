//! `sdk` — the MediaTree module SDK (task card C3).
//!
//! One module implementation, two ways to run it (ADR "对原规划的优化" #5):
//!
//! | mode | entry point | transport |
//! |---|---|---|
//! | in-process | [`Sdk::mount`] → [`Mounted`] (`tower::Service`) | none: the host, a test or another module calls the router directly with `tower::ServiceExt::oneshot` |
//! | standalone process | [`Sdk::serve_uds`] | HTTP/1.1 over a Unix domain socket at `$MT_SOCKET` (03 §3.1, 03 §3.2) |
//!
//! Both modes share the *same* router, so a behaviour verified in a unit test is
//! the behaviour served to the gateway. Nothing in this crate branches on the
//! transport.
//!
//! # What the SDK owns
//!
//! Everything that is not business logic:
//!
//! * **Route declaration and verification** ([`ModuleRoutes`], [`verify_routes`]):
//!   03 §1 says a module may neither add a route nor promote one to `public`, so
//!   mounting refuses a module whose registered routes differ from its
//!   [`ModuleManifest`]. The auth level is *always* read from the manifest, never
//!   from the module's own registration.
//! * **Internal token** ([`InternalToken`], [`middleware`]): 03 §3.2 — every
//!   request must carry `X-MT-Internal-Token`; a missing or wrong token is
//!   answered with `401 {"detail": "Unauthorized"}` (03 §1.1).
//! * **`X-MT-Auth` re-check** ([`headers::RouteTable`]): the gateway already
//!   authenticated the caller, so this is the "double insurance" 03 §3.2 asks
//!   for: a request whose asserted level does not satisfy the manifest's
//!   declared level for that route is rejected.
//! * **`/internal/*`** (03 §3.3): `health`, `ready`, `drain`, `state`, `metrics`.
//! * **Lifecycle** ([`DrainRegistry`], [`ModuleHandle`]): the `ready → draining →
//!   stopped` half of 04 §1/§2 that lives inside a module process.
//! * **Logging** ([`logging`]): `MT_LOG_FORMAT=json` switches stdout to one JSON
//!   object per line, which is what lets the host aggregate logs (03 §3.1).
//! * **The module → host client** ([`InternalClient`], [`ConfigWatcher`]): 03 §3.4
//!   internal APIs, of which this card implements config read + subscription.
//!
//! # What a module owns
//!
//! Business state. [`Module`] carries no mutable process global: a module is an
//! ordinary object behind an `Arc`, its caches live in its own fields, and
//! anything that must survive a restart goes through the host tasks API
//! (06 red line 4, C6). This crate has no `static mut`, no `Lazy<Mutex<…>>` and
//! no SQL (red lines 3 and 4); `cargo xtask check-globals` / `check-sql` scan it
//! on every run.
//!
//! # Ownership
//!
//! `rust/crates/sdk/` belongs to lane C (07-workstreams.md §1); red lines 1–6 of
//! 06-collaboration.md apply. Dependencies are exactly ADR-004's HTTP stack
//! (`tokio` + `axum` + `tower` + `hyper`); no process spawning (red line 5), no
//! SQLite (red line 3), no outbound network: a module only speaks to the host
//! over its UDS socket.

#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rust_2018_idioms)]

pub mod client;
pub mod config;
pub mod context;
pub mod demo;
pub mod drain;
pub mod error;
pub mod headers;
pub mod internal;
pub mod logging;
pub mod metrics;
pub mod middleware;
pub mod module;
pub mod routes;
pub mod runner;
pub mod token;

pub use client::{ClientError, EventStream, InternalClient, LineReader};
pub use config::{ConfigError, ConfigFilter, ConfigHandle, ConfigSnapshot, ConfigWatcher};
pub use context::{ContextError, LogFormat, ModuleContext};
pub use drain::{DrainRegistry, DrainSnapshot, DrainStatus};
pub use error::{LogError, MountError, ServeError};
pub use headers::{
    RouteTable, AUTH_HEADER, GENERATION_HEADER, INTERNAL_TOKEN_HEADER, REQUEST_ID_HEADER,
};
pub use internal::{ModuleProbe, ProbeFor, INTERNAL_PREFIX};
pub use metrics::{MetricKind, MetricSample, Metrics};
pub use module::{
    Module, ModuleHandle, ModulePhase, Readiness, SignalExit, StateSummary, TaskSummary,
};
pub use routes::{verify_routes, DeclaredRoute, ModuleRoutes};
pub use runner::{Mounted, Sdk, ServeExit, ServeOptions};
pub use token::{InternalToken, TokenError};

/// The manifest document every module ships next to its binary (03 §2).
pub use contracts::manifest::ModuleManifest;
/// The auth levels `X-MT-Auth` can carry (03 §3.2).
pub use contracts::routes::Auth;
