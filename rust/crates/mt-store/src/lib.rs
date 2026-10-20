//! `mt-store` — the only crate allowed to hold SQL (red line 3 in
//! `docs/rust-refactor/06-collaboration.md`).
//!
//! D1 (this slice) ships [`migrate`]: a statement-for-statement port of
//! `backend/app/db/migrations.py:init_schema()` plus the one-shot
//! `media_root = ''` cleanup approved as DIFF-009.
//!
//! D2 will add `open_readonly`, the authorizer and the typed query functions.

#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![deny(missing_debug_implementations)]

pub mod migrate;
pub mod schema;

pub use migrate::{
    configure_connection, is_expected_migration_error, migrate, open_and_migrate, MigrationError,
    MigrationReport, MigrationStep,
};
pub use schema::{dump_schema, DUMP_HEADER};
