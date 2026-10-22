//! The `catalog` module: all 29 rows of the catalog contract (E1a read, E1b write).
//!
//! # What this crate is
//!
//! `docs/rust-refactor/07-workstreams.md` row E1 is "29 条路由的 harness 零差异",
//! split into E1a (read), E1b (write) and E1c (library settings and passwords).
//! E1a delivered the 13 read rows; E1b adds the 16 write rows, so the crate now
//! serves the contract's full 29 and ships the matching `module.json`.
//!
//! # The 13 read rows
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
//! # The 16 write rows (E1b)
//!
//! | route | command (§4.2) | DIFF / note |
//! |---|---|---|
//! | `POST /api/setup/save` | `catalog.setup.save` | publishes `setup.completed` |
//! | `POST /api/library-settings` | `catalog.library_settings.save` | DIFF-062 |
//! | `PUT /api/folder/edit` | `catalog.folder.edit` | **DIFF-030** |
//! | `POST /api/folder/delete` | `catalog.folder.delete` | **the fenced one** |
//! | `POST /api/folder/watched` | `catalog.folder.set_watched` | |
//! | `POST /api/folder/specials` | `catalog.folder_specials.set` | answers the GET body |
//! | `PUT /api/movies/{id}` | `catalog.movie.edit` | five columns |
//! | `DELETE /api/movies/{id}` | `catalog.movie.delete` | |
//! | `POST /api/library-passwords` | `catalog.library_passwords.set` | |
//! | `POST /api/categories` | `catalog.categories.create` | DIFF-051 |
//! | `PUT /api/categories/{id}` | `catalog.categories.update` | DIFF-051 |
//! | `DELETE /api/categories/{id}` | `catalog.categories.delete` | |
//! | `POST /api/movies/{id}/tags` | `catalog.tags.add` | |
//! | `DELETE /api/movies/{id}/tags/{tag}` | `catalog.tags.remove` | |
//! | `POST /api/review-queue/{id}/approve` | `catalog.review.approve` | **DIFF-019** |
//! | `POST /api/review-queue/clear` | `catalog.review.clear` | **DIFF-019** |
//!
//! **Four of those sixteen commands exist in storaged today** (`catalog.tags.add`,
//! `catalog.tags.remove` implemented; `catalog.folder.delete`, `catalog.setup.save`
//! registered as `implemented: false`), so the other twelve answer
//! `400 unknown_command` and the two reservations `501 not_implemented`. That gap is
//! D3's, not this card's: the fix is command bodies in `services/storaged`, which
//! red line 3 forbids this module from writing. The state is recorded in
//! `docs/rust-refactor/lanes/E/E1b.md` §6 with the exact per-route table.
//!
//! # `module.json`
//!
//! `cargo xtask check-routes` compares the manifest on disk against **every** row
//! `contracts/routes.yaml` assigns to its `id`, in both directions, and
//! `sdk::verify_routes` requires the registered handlers to equal the manifest's
//! `routes[]` exactly. Now that all 29 rows exist, the shipped
//! [`module.json`](../module.json) is generated from
//! [`manifest::catalog_manifest_json`] and compared byte-for-byte by
//! `tests/manifest_file.rs`, so the file cannot drift from the table.
//!
//! # Layering
//!
//! ```text
//! axum handler (handlers.rs, writes.rs)
//!   → parameter/body validation (params.rs, query.rs, body.rs)
//!   → reads:  mt_store::queries::* (typed, read-only, authorizer-guarded)
//!   → writes: storaged `POST /cmd/<name>` through write.rs (one column group)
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
pub mod write;
pub mod writes;

pub use module::CatalogModule;
pub use state::Catalog;
