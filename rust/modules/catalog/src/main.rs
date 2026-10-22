//! `mod-catalog`: the shipped `catalog` binary (task card C4b).
//!
//! # Why this file exists
//!
//! `modules/catalog` was a **library** (`E1a`). The supervisor can only `exec` a
//! file, so the P1 gate's first condition — "host 启动 … catalog …" — was
//! unmeetable no matter what the host did, and the report recorded it against
//! `C5 / D3 / E1` (`lanes/_gates/P1.md` §3 defect 2). `E1a`'s own notes say the
//! manifest has to wait for `E1b` (a 13-row `module.json` would fail
//! `cargo xtask check-routes` against the contract's 29 catalog rows), and that is
//! unchanged: this binary is the shell that lets a *packaged* catalog start, and
//! the package's `module.json` remains `E1b`'s deliverable.
//!
//! # What it does
//!
//! `03 §3.1` gives every supervised process its identity and paths through the
//! environment, and `sdk::ModuleContext::from_env` already reads all eleven
//! variables. So the whole program is:
//!
//! 1. `ModuleContext::from_env` — the contract, not a second copy of it;
//! 2. `CatalogModule::from_context` — `MT_DB_PATH` seeds the read-only database and
//!    `MT_MEDIA_ROOT` the library list (`E1a`'s own builder);
//! 3. `Sdk::new` — which runs `sdk::verify_routes`, so a packaged catalog whose
//!    route table disagrees with its manifest refuses to mount instead of serving a
//!    half-correct API;
//! 4. `Sdk::serve_uds` on `MT_SOCKET`, with `SIGTERM` wired to the SDK's own
//!    shutdown so `04 §1`'s drain works.
//!
//! # The one check that is not the SDK's
//!
//! A catalog with no readable database would answer `/internal/ready` 200 (the SDK
//! only knows what the module tells it) and every business route 500. That is a
//! worse failure than not starting, so [`main`] refuses to mark itself ready and
//! exits with a Chinese reason naming `MT_DB_PATH`. It is a *configuration* check,
//! not a second implementation of `/api/movies`.

#![forbid(unsafe_code)]

use std::sync::Arc;

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("mod-catalog: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let context = sdk::ModuleContext::from_env().map_err(|error| {
        format!("无法读取 03 §3.1 的环境变量：{error}（MT_MODULE_ID / MT_GEN / MT_SOCKET / MT_INTERNAL_TOKEN …）")
    })?;
    let socket = context
        .socket_path()
        .map_err(|error| format!("缺少 MT_SOCKET：{error}"))?
        .to_path_buf();
    eprintln!(
        "mod-catalog: module={} gen={} socket={} db={} media_root={}",
        context.module_id,
        context.generation,
        socket.display(),
        context
            .db_path
            .as_ref()
            .map_or_else(|| "-".to_string(), |path| path.display().to_string()),
        context
            .media_root
            .as_ref()
            .map_or_else(|| "-".to_string(), |path| path.display().to_string()),
    );

    let module = catalog::CatalogModule::from_context(&context);
    if !module.has_db() {
        return Err(format!(
            "读不到数据库 {}；catalog 的每条路由都会 500，所以拒绝启动（检查 MT_DB_PATH 与挂载）",
            context
                .db_path
                .as_ref()
                .map_or_else(|| "<未设置>".to_string(), |path| path.display().to_string())
        ));
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("无法创建运行时：{error}"))?;
    runtime.block_on(async move {
        let sdk = sdk::Sdk::new(Arc::new(module), context)
            .map_err(|error| format!("catalog 拒绝挂载（03 §1 的路由校验）：{error}"))?;
        sdk.handle().mark_ready();
        // `ModuleHandle::watch_os_signals` is what turns `SIGTERM` into the SDK's
        // shutdown, which is how `04 §1`'s drain reaches a module.
        let signals = sdk.handle().watch_os_signals();
        let exit = sdk
            .serve_uds(sdk::ServeOptions::new(socket))
            .await
            .map_err(|error| format!("监听失败：{error}"))?;
        let _ = signals.await;
        eprintln!("mod-catalog: 停止（{}）", exit.as_str());
        Ok(())
    })
}
