//! The host: everything in MediaTree runs below it, see `README.md`.
//!
//! [`launcher`] is PID 1 and chooses the version to run. [`service`] is that version's
//! supervisor: it starts `storaged`, the modules, the plugins and the gateway, and answers
//! them on its own socket ([`http`]).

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
pub mod ready;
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

pub use capabilities::{Provider, Registration, Registry};
pub use config::{Config, ConfigError, ConfigFile, PatchError};
pub use hotswap::{Engine, Outcome, Stage, TrustedKeys, Validated, ValidationFailure, CRASH_WATCH};
pub use identity::RootKey;
pub use lifecycle::{
    backoff_for, FailureWindow, ModuleState, Policy, ReadinessStreak, DEGRADED_AFTER_FAILURES,
    FAILURE_LIMIT, FAILURE_WINDOW,
};
pub use logs::LogFile;
pub use runtime_db::{RuntimeDb, SwapOutcome};
pub use supervisor::{Command, HostPaths, ModuleSpec, ModuleStatus, Recorder, Supervisor};
pub use version::{CurrentSource, VersionState};
