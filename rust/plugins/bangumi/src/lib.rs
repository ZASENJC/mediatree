//! MediaTree Bangumi scraper plugin (task card E8).
//!
//! # Scope
//!
//! `docs/rust-refactor/specs/bangumi-javdb.md` §0-Q3: the three-stage fallback this
//! card implements is **within** Bangumi (multi-query, `type=6`, alias). The
//! cross-source chain (`bangumi` → `tmdb_tv_search` → `tmdb_movie_search`) is metadata
//! orchestration (`scanner.build_fallback_chain`), i.e. B3a / E10, and is deliberately
//! absent here.
//!
//! # Layers
//!
//! | module | Python source | role |
//! |---|---|---|
//! | [`api`] | `bangumi.py` | URL building, projections, `infobox` → cast/crew |
//! | [`naming`] | `title_match.py` (subset) | `clean_search_title`, `build_search_queries`, `candidate_title_matches` |
//! | [`pyjson`] | `json.dumps(..., ensure_ascii=False)` | the byte format of `scraper-raw` |
//! | [`json`] | `json.loads` | order- and shape-preserving reader |
//! | [`convert`] | `scrapers/utils.py` | the 31-field `apply-fields` projection |
//! | [`plugin`] | `scrapers/bangumi_scraper.py` | `search` / `detail` / `resolve` / `episodes` / `extras` |
//! | `bindings` + `component` | — | the `mediatree:scraper@1` component export (wasm32 only) |
//!
//! `html.unescape` comes from `plugin-support`. [`pyjson`] stays local: `mt-store`'s version links SQLite and cannot
//! compile for Wasm.

// `deny` rather than `forbid`, for the reason E6's reference component records: the
// `wit_bindgen::generate!` / `export!` macros emit `unsafe extern "C"` trampolines, and
// `forbid` cannot be lifted for one item. Every hand-written line stays checked, and
// `src/bindings.rs` is the single `#[allow(unsafe_code)]` in the tree (generated code
// only). See that file's module docs.
#![deny(unsafe_code)]

// The component export only exists for the Wasm target: `wit-bindgen`'s generated
// imports are only satisfiable inside a component host, so the host build must not link
// them.
#[cfg(target_arch = "wasm32")]
mod bindings;
#[cfg(target_arch = "wasm32")]
mod component;

pub mod api;
pub mod convert;
pub mod json;
pub mod naming;
pub mod plugin;
pub mod pyjson;

pub use plugin::{BangumiScraper, Host, ScrapeContext, ScrapeError};
