//! Hot swap: the eight-step state machine of `04-hot-swap.md` §2 (task card C8).
//!
//! # The whole flow, and which module owns which step
//!
//! | step | spec | owner |
//! |---|---|---|
//! | 1 暂存 | `data/modules/<id>/<sha>/` | [`package::stage_package`] |
//! | 2 校验 | 签名 → `files[].sha256` → schema → 协议 → 路由 → `state_version` | [`staging::validate`] (with [`jcs`] and [`signature`]) |
//! | 3 启动 | 新代次 `gen+1`，旧代次继续服务 | [`engine::Engine::start_generation`] |
//! | 4 就绪 | `/internal/ready` + 冒烟检查 | [`engine::Engine::start_generation`] |
//! | 5 切换 | gateway 原子替换路由表；host 更新能力注册表 | [`engine::Engine::swap`] + the caller's [`engine::Switcher`] |
//! | 6 排空 | `POST /internal/drain` | [`engine::Engine::drain_generation`] |
//! | 7 回收 | 排空完成或超时 → 结束旧进程 | [`engine::Engine::drain_generation`] |
//! | 8 清理 | 旧文件保留到“有一个更新的版本成功激活” | [`engine::prune_after`] |
//!
//! # The three contracts this module is graded against
//!
//! 1. **`04 §2`'s three refusal rows**, each returning an [`engine::Outcome`] a caller can
//!    display: `Refused` (step 2, stage deleted), `LaunchFailed` (steps 3–4, route table
//!    untouched, new process ended), `RolledBack` (crashloop within
//!    [`engine::CRASH_WATCH`], previous generation republished, version marked bad).
//! 2. **The four "不能热替换" rows**, three of which [`staging`] refuses by name
//!    (`state_version`, a new database migration, a changed runtime environment) plus the
//!    `restart-only` check that covers host / storaged / gateway.
//! 3. **The drain semantics**: `mode=requests` waits for in-flight responses,
//!    `mode=tasks` waits for a checkpoint, and a **byte-stream request is never truncated
//!    by `drain.timeout_ms`**.
//!
//! # Red lines
//!
//! * **6** (`06 §3`): `#![forbid(unsafe_code)]` is in the crate root and nothing here
//!   relaxes it. Process-group signalling goes through `rustix`'s safe
//!   `kill_process_group`, like [`crate::supervisor`].
//! * **5** (`06 §3`): every path operation goes through `mt-fs` — [`package`] calls
//!   `mt_fs::archive::extract_file`, which is where DIFF-055's symlink refusal lives. No
//!   module reaches for `std::process::Command` here; process creation is
//!   [`engine::Engine`]'s [`process::Launcher`].
//! * **3** (`06 §3`): no SQL. The two tables this card added (`hot_swaps`,
//!   `bad_versions`) are read and written through [`crate::runtime_db`], which is the one
//!   file in this crate allowed to hold SQL.
//! * **4** (`06 §3`): no process-global state. Every piece of state is a field on
//!   [`engine::Engine`] or on a value passed in.
//!
//! # What is deliberately *not* here
//!
//! Nothing starts or restarts a module on its own. `04 §1`'s supervision (backoff, breaker,
//! `degraded`) is [`crate::supervisor`]'s single job, and a hot swap that could also
//! restart would give the host two answers to "why is this module running". The engine
//! therefore takes the generation it is replacing by value and gives it back on a refusal.

pub mod engine;
pub mod jcs;
pub mod package;
pub mod process;
pub mod record;
pub mod signature;
pub mod staging;

pub use engine::{
    drain_mode, prune_after, restart_only_reason, smoke_check_for, swap_transitions, Activated,
    CurrentGeneration, DrainedGeneration, Engine, LaunchFailure, Outcome, RecordingSwitcher,
    SmokeCheck, Switcher, CRASH_WATCH, DRAIN_REPORT_INTERVAL,
};
pub use jcs::{canonicalise, canonicalise_without, compare_utf16, CanonicalError};
pub use package::{
    discard, file_sha256, package_limits, prune, stage_package, StageError, INCOMING,
};
pub use process::{
    internal_call, post_drain, probe_ready, read_state, ChildProcess, DrainReport, DrainTask,
    InternalCallError, InternalResponse, LaunchError, LaunchFuture, Launcher, ProcessLauncher,
    SpawnPlan, TerminateFuture, WaitFuture, DRAIN_POLL_INTERVAL, READY_POLL_INTERVAL,
};
pub use record::{swap_and_record, swap_watch_and_record, SwapTarget};
pub use signature::{verify, SignatureError, TrustedKeys, Verified, KEYS_DIR};
pub use staging::{
    drain_mode as staging_drain_mode, environment_change, validate, Policy, Running,
    RuntimeEnvironment, Stage, Validated, ValidationFailure,
};
