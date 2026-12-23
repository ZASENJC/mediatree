//! `mt-store` — the only crate allowed to hold SQL (red line 3 in
//! `docs/rust-refactor/06-collaboration.md`).
//!
//! D1 (this slice) ships [`migrate`]: a statement-for-statement port of
//! `backend/app/db/migrations.py:init_schema()` plus the one-shot
//! `media_root = ''` cleanup approved as DIFF-009.
//!
//! D2 (this slice) adds [`readonly`] — `open_readonly` with an authorizer that
//! allows only `SQLITE_READ`/`SQLITE_SELECT`/`SQLITE_FUNCTION` per the manifest
//! grant — and [`pyjson`], the byte-exact `json.dumps(..., ensure_ascii=False)`
//! writer required by `03-contracts.md` §1.2.

#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![deny(missing_debug_implementations)]

pub mod migrate;
pub mod pyjson;
pub mod pyjson_parse;
pub mod queries;
pub mod readonly;
pub mod removed;
pub mod row;
pub mod rows;
pub mod schema;
pub mod sql;

pub use migrate::{
    configure_connection, is_expected_migration_error, migrate, open_and_migrate, MigrationError,
    MigrationReport, MigrationStep,
};
pub use pyjson::{py_json_dumps, py_json_dumps_ascii, py_json_dumps_indent2, Value};
pub use pyjson_parse::{parse_json, ParseError, ParseErrorKind};
pub use queries::{QueryError, WEB_USER_ID};
pub use readonly::{open_readonly, DeniedBy, OpenError, ReadGrant, ReadOnlyStore, BUSY_TIMEOUT_MS};
pub use row::{Column, ColumnType, Row};
pub use rows::{
    CategoryRow, FolderSpecialSettingRow, LibrarySettingRow, MissingColumn, MovieRow, TagRow,
    UserDataRow,
};
pub use schema::{dump_schema, DUMP_HEADER};
