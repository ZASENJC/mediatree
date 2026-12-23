//! `host` — the MediaTree host: PID 1 supervisor, capability registry, generations,
//! `runtime.db`, config service, and `/api/version` (task card C4).
//!
//! `docs/rust-refactor/02-architecture.md` §1 puts `mt-host` at the top of the
//! process tree:
//!
//! ```text
//! mt-host（PID 1）：监管全部进程 · 能力注册 · 代次/热替换 · 配置服务（config.json）
//!                   · 任务与事件（data/runtime.db） · 日志聚合（data/logs/mediatree.log）
//! ```
//!
//! # The four slices of this card, and where each lives
//!
//! | slice | spec | module |
//! |---|---|---|
//! | **C4a** supervision | `04 §1` (the state machine, backoff, breaker, `degraded`, `SIGTERM`) | [`lifecycle`] (pure) + [`supervisor`] (effects) |
//! | **C4b** registration and generations | `02 §3.1`, `03 §2`, `03 §7` | [`capabilities`] |
//! | **C4c** config and version | `specs/auth-gateway.md` §6, `specs/updater-delivery.md` Q5, DIFF-006 / DIFF-015 | [`config`] + [`version`] |
//! | **C4d** logs and `runtime.db` | `02 §5`, `05 §6`, `03 §3.4` | [`logs`] + [`runtime_db`] |
//!
//! # C8's slice
//!
//! [`hotswap`] is the eight-step upgrade state machine of `04 §2`: staging, validation
//! (ed25519 over the JCS form, `files[].sha256`, schema, protocol, routes, `state_version`),
//! launching `gen+1`, waiting for `/internal/ready` plus the smoke check, the atomic switch,
//! the drain, reclamation and cleanup — with all three of §2's refusal rows and all four of
//! its "不能热替换" rows implemented. It is additive: nothing in [`supervisor`] changed
//! behaviour, because `04 §1`'s supervision and `04 §2`'s upgrade are two different
//! responsibilities and giving the host two answers to "why is this module running" would be
//! a bug.
//!
//! [`http`] is the surface all four answer on, and [`bootstrap`] is the start-up
//! sequence — including the DIFF-006 refusal, which is the one behaviour of this card
//! a user can observe as "the service will not start".
//!
//! # The three red lines this crate is built around
//!
//! * **Red line 3** (`06 §3`): SQL only in `services/storaged`, `crates/mt-store` and
//!   `services/host` — and here only for `runtime.db`. [`runtime_db`] is the single
//!   file with SQL in it; `browser.db` is never opened.
//! * **Red line 4** (`06 §3`): no process-global mutable state. Every piece of state
//!   is a field: [`supervisor::Supervisor`] is an `Arc<Inner>` with `tokio::Mutex`
//!   fields, [`runtime_db::RuntimeDb`] owns its one connection, [`logs::LogFile`]
//!   owns its file handle. `cargo xtask check-globals` scans this crate like any other.
//! * **Red line 6** (`06 §3`): `#![forbid(unsafe_code)]` in the crate root, and the
//!   one place that needs a process-group signal uses `rustix`'s **safe**
//!   `kill_process_group` rather than `libc`, so the attribute is never relaxed.
//!
//! # Deviations, recorded in `docs/rust-refactor/lanes/C/C4.md` §7
//!
//! 1. Supervised modules are spawned with `tokio::process` rather than `mt-proc`,
//!    because `mt_proc::Child` captures output only at exit and a module runs for
//!    hours. The reclamation guarantees are kept by hand (`process_group(0)` +
//!    `SIGTERM`/2 s/`SIGKILL` through `rustix`).
//! 2. `cargo xtask check-sql`'s "`UPDATE `" needle also matches a doc comment, so the
//!    SQL in [`runtime_db`] is written without the trailing space in comments.

#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rust_2018_idioms)]

pub mod application;
pub mod bootstrap;
pub mod capabilities;
mod children;
pub mod config;
pub mod events;
pub mod hotswap;
pub mod http;
pub mod identity;
pub mod ids;
pub mod launcher;
pub mod lifecycle;
pub mod logs;
pub mod migration;
pub mod modules;
pub mod plugins;
#[cfg(target_os = "linux")]
pub mod reset_admin;
pub mod run_dir;
pub mod runtime_db;
pub mod service;
mod signals;
pub mod supervisor;
pub mod tasks;
mod trial;
pub mod version;

pub use capabilities::{Provider, Registration, Registry, Resolution};
pub use config::{Config, ConfigError, ConfigFile, PatchError};
pub use hotswap::{Engine, Outcome, Stage, TrustedKeys, Validated, ValidationFailure, CRASH_WATCH};
pub use identity::RootKey;
pub use lifecycle::{
    backoff_for, FailureWindow, ModuleState, Policy, ReadinessStreak, DEGRADED_AFTER_FAILURES,
    FAILURE_LIMIT, FAILURE_WINDOW,
};
pub use logs::{LogFile, MAX_BYTES};
pub use runtime_db::{RuntimeDb, SwapOutcome};
pub use supervisor::{Command, HostPaths, ModuleSpec, ModuleStatus, Recorder, Supervisor};
pub use version::{CurrentSource, VersionState};
