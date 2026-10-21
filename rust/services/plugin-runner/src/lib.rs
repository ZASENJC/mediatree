//! `plugin-runner` — the MediaTree Wasm plugin host (task card E6).
//!
//! # What this process is
//!
//! ADR-005 says each Wasm plugin runs in its **own process**, supervised by
//! `mt-host`. This binary is that process: it loads one `mediatree:scraper@1`
//! component and owns every capability the component may reach.
//!
//! # What it enforces (`03-contracts.md` section 8, `02-architecture.md` §7)
//!
//! | Rule | Where |
//! |---|---|
//! | 64 MiB linear memory per call | [`runtime`] (`StoreLimits`) |
//! | 30 s per call, fuel + epoch | [`runtime`] (`set_fuel` / `set_epoch_deadline`) |
//! | 4 concurrent calls | [`runtime`] (`Semaphore`) |
//! | `http-fetch` allowlist, per-hop redirect check, 8 MiB body cap | [`net`] |
//! | `net.min_interval_ms` start-to-start spacing (Javdatabase 3 s) | [`net`] |
//! | `cache-*` B4 semantics (bypass skips reads only, empty → DELETE, TTL clamp) | [`cache`] + [`runtime`] |
//! | `config-get` limited to `config_keys` | [`runtime`] |
//! | single-flight, isolated per plugin | [`singleflight`] |
//!
//! # What it deliberately does not do
//!
//! The cross-source fallback chain, the "accept this scrape result" gate,
//! `pending_review`, and every write to `movies` belong to `mod-metadata`
//! (B3a). A plugin only ever returns data (ADR-008).

#![forbid(unsafe_code)]

pub mod bindings;
pub mod cache;
pub mod json;
pub mod manifest;
pub mod net;
pub mod runtime;
pub mod singleflight;

pub use cache::{CacheStore, CachedValue, Clock, FileCacheStore, MemoryCacheStore, SystemClock};
pub use manifest::{Manifest, ManifestError};
pub use net::{HttpRequest, HttpResponse, NetPolicy, Transport};
pub use runtime::{
    CachePutOutcome, PluginDescription, PluginError, PluginRunner, ResolveInput, ResolveMode,
    RunnerConfig, ScrapeContext,
};
pub use singleflight::SingleFlight;

/// The WIT boundary this crate hosts, for logs and for the plugin manager.
pub const WIT_PACKAGE: &str = "mediatree:scraper@1.0.0";

/// The WIT world a plugin must export.
pub const WIT_WORLD: &str = "scraper-plugin";
