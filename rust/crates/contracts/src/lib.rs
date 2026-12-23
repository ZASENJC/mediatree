//! `contracts` — MediaTree's contract crate (task card C2).
//!
//! This crate is the single machine-readable owner of:
//!
//! | module | contract |
//! |---|---|
//! | [`error`] | the FastAPI-compatible error envelope (03 §1.1) |
//! | [`body`] | which request bodies count as JSON |
//! | [`manifest`] | `module.json` / [`manifest::ModuleManifest`] (03 §2) |
//! | [`events`] | the event envelope (03 §5) and the registered event types (02 §3.2) |
//! | [`routes`] | the frozen route table, generated from `contracts/routes.yaml` (03 §1) |
//! | [`dto`] | every route's request/response DTO (03 §1.2) |
//! | [`pyjson`] | the boundary to `mt-store`'s `py_json_dumps` (03 §1.2, 05 §1) |
//! | [`schema`] | the checked-in `contracts/*.schema.json` documents (03 §2, §5) |
//!
//! # The three serialization rules this crate exists to protect
//!
//! 03-contracts.md §1.2 forbids "tidying up" the frozen Python JSON. The crate
//! therefore encodes three distinctions that a naive `#[derive(Serialize)]` model
//! would erase:
//!
//! 1. **`null` vs an absent key.** [`dto::generated`] expresses the tri-state with
//!    `Option<Option<T>>`, where the outer `None` means "not serialized at all".
//! 2. **`int` vs `float`.** [`dto::Number`] preserves whichever form Python emitted
//!    (`position` is `0` on a fresh row and `1800.0` after a save).
//! 3. **`0`/`1` vs `false`/`true`.** `catalog.library_settings.list[].enabled` and
//!    `catalog.movies[].pending_review` stay integers; `played`, `locked` and
//!    `folder_watched` stay booleans. Nothing here coerces one into the other.
//!
//! # Ownership
//!
//! Path ownership is 07-workstreams.md §1; the crate belongs to lane A (contract
//! owner). Red line 3 of 06-collaboration.md applies in full: this crate contains
//! no SQL and no `rusqlite` dependency, which `cargo xtask check-sql` enforces.
//!
//! `#![forbid(unsafe_code)]` is required by red line 6 for crate roots that are
//! not `mt-*` shared libraries, and there is nothing here that would need an
//! exception.

#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rust_2018_idioms)]

pub mod body;
pub mod dto;
pub mod error;
pub mod events;
pub mod manifest;
pub mod pyjson;
pub mod routes;
pub mod schema;

pub use error::{Detail, ErrorCode, ErrorEnvelope, ValidationError};
pub use events::{EventEnvelope, EventType};
pub use manifest::{
    ConfigKey, Drain, DrainMode, FileEntry, Health, HotSwap, ManifestError, ModuleKind,
    ModuleManifest, ModuleRoute, Permissions, Platform, Protocol, RequiredCapability, Resources,
    Signature, StorageSpec,
};
pub use routes::{Auth, Route, ROUTES};
