//! The `catalog` module: the read half of the catalog contract (E1a).
//!
//! # What this crate is
//!
//! `docs/rust-refactor/07-workstreams.md` row E1 is "29 条路由的 harness 零差异",
//! split into E1a (read), E1b (write) and E1c (library settings and passwords).
//! This crate implements the 13 read rows:
//!
//! | route | DIFF | note |
//! |---|---|---|
//! | `GET /api/setup/status` | — | `needs_setup` + roots |
//! | `GET /api/library-settings` | DIFF-064 (E1c) | top-level array |
//! | `GET /api/folders` | **DIFF-021** | one subtree per library |
//! | `GET /api/search` | DIFF-026 | empty `q` short-circuits |
//! | `GET /api/movies` | **DIFF-061** | `cast`/`crew` stay strings |
//! | `GET /api/favorites` | DIFF-061 | same shape as `movies` |
//! | `GET /api/detail/{movie_id}` | **DIFF-061** | `cast`/`crew` parsed |
//! | `GET /api/folder/specials` | **DIFF-061** | `cast`/`crew` forced to `[]` |
//! | `GET /api/media-roots` | — | three sources merged |
//! | `GET /api/library-passwords` | — | never returns a hash |
//! | `POST /api/library-verify` | DIFF-011 | advisory only |
//! | `GET /api/categories` | — | `movie_ids` decoded |
//! | `GET /api/review-queue` | **DIFF-019** | filter lives in `mt-store` |
//!
//! # Why there is no `module.json` yet
//!
//! `cargo xtask check-routes` compares a manifest on disk against **every** row
//! `contracts/routes.yaml` assigns to its `id`, and `sdk::verify_routes` requires
//! the registered handlers to equal the manifest's `routes[]` exactly. A 13-row
//! manifest therefore cannot exist: it would be reported as 16 missing routes and
//! would also fail the mount. E1b ships the manifest together with the other 16
//! rows; until then `routes::READ_ROUTES` is the single source of truth for the
//! route table, and `manifest::catalog_manifest` builds an in-memory manifest from
//! it so the SDK's verification still runs (and is still tested).
//!
//! # Layering
//!
//! ```text
//! axum handler (handlers.rs)
//!   → parameter/body validation (params.rs, query.rs, body.rs)
//!   → mt_store::queries::* (typed, read-only, authorizer-guarded)
//!   → pyjson + http.rs (byte-exact Python bodies)
//! ```
//!
//! No SQL, no `unsafe`, no process global, no outbound network: red lines 2–6 of
//! `06-collaboration.md`, each of which `cargo xtask check-all` enforces.

#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![deny(missing_debug_implementations)]

pub mod body;
pub mod config;
pub mod db;
pub mod failure;
pub mod handlers;
pub mod http;
pub mod manifest;
pub mod module;
pub mod params;
pub mod query;
pub mod routes;
pub mod state;
pub mod tree;

pub use module::CatalogModule;
pub use state::Catalog;
