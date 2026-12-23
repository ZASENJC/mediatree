//! MediaTree 模块 SDK。写模块的步骤见本目录的 `README.md`。
//!
//! 同一个 [`Module`] 有两种运行方式：[`Sdk::mount`] 在进程内直接调用（测试用），
//! [`run_module`] 作为独立进程监听 `$MT_SOCKET`。两者用同一个路由器。

#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rust_2018_idioms)]

pub mod client;
pub mod config;
pub mod context;
pub mod drain;
pub mod error;
pub mod headers;
pub mod ids;
pub mod internal;
pub mod libraries;
pub mod logging;
pub mod metrics;
pub mod middleware;
pub mod module;
pub mod platform;
mod pool;
pub mod routes;
mod run;
pub mod runner;
#[cfg(feature = "testkit")]
pub mod testkit;
pub mod token;
pub mod web;

pub use client::{ClientError, EventStream, InternalClient, LineReader};
pub use config::{Config, ConfigError, ConfigFilter, ConfigHandle, ConfigSnapshot, ConfigWatcher};
pub use context::{ContextError, LogFormat, ModuleContext};
pub use drain::{DrainRegistry, DrainSnapshot, DrainStatus};
pub use error::{LogError, MountError, ServeError};
pub use headers::{
    RouteTable, AUTH_HEADER, GENERATION_HEADER, INTERNAL_TOKEN_HEADER, MODULE_HEADER,
    REQUEST_ID_HEADER,
};
pub use internal::{ModuleProbe, ProbeFor, INTERNAL_PREFIX};
pub use libraries::{enabled_library, Libraries};
pub use metrics::{MetricKind, MetricSample, Metrics};
pub use module::{
    Module, ModuleHandle, ModulePhase, Readiness, SignalExit, StateSummary, TaskSummary,
};
pub use platform::{
    Capabilities, CapabilityError, Database, DatabaseError, Events, Lease, NewTask, Platform,
    Started, StorageClient, StorageError, Task, TaskHandle, TaskQuery, TaskState, Tasks,
};
pub use routes::{verify_routes, DeclaredRoute, ModuleRoutes, Routes};
pub use run::run_module;
pub use runner::{Mounted, Sdk, ServeExit, ServeOptions};
pub use token::{InternalToken, TokenError};

pub use contracts::events::{EventEnvelope, EventType};
pub use contracts::manifest::ModuleManifest;
pub use contracts::routes::Auth;
pub use storage_api::{BatchEntry, CmdResponse, CommandName, ErrorCode, Scope};

/// 取锁；持锁线程 panic 过也照常取，锁里只放可以整体替换的数据。
pub fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
fn example_manifest() -> ModuleManifest {
    ModuleManifest::from_json(include_str!("../tests/support/demo.json")).expect("a valid manifest")
}
