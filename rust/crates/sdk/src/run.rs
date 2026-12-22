use std::convert::Infallible;
use std::fmt::Display;
use std::future::Future;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use crate::context::ModuleContext;
use crate::module::Module;
use crate::platform::Platform;
use crate::runner::{Sdk, ServeOptions};

/// 环境变量或清单不对，重启也不会好。
const EXIT_MISCONFIGURED: u8 = 2;
/// 任务写完最后状态的时间；host 在 SIGTERM 两秒后发 SIGKILL。
const TASK_GRACE: Duration = Duration::from_millis(500);

/// 模块进程的入口，`main` 直接返回它的结果。
///
/// 依次完成：读环境变量、初始化日志、建运行时、用 `build` 构造模块、核对路由、监听
/// `MT_SOCKET`、读配置、调用 [`Module::start`]、报告就绪；收到 SIGTERM / SIGINT 或 host
/// 排空后收尾退出。退出码：0 正常，1 启动或运行失败，2 环境变量或清单有误。
pub fn run_module<M, F, Fut, E>(build: F) -> ExitCode
where
    M: Module,
    F: FnOnce(Platform) -> Fut,
    Fut: Future<Output = Result<M, E>>,
    E: Display,
{
    let context = match ModuleContext::from_env() {
        Ok(context) => context,
        Err(error) => return misconfigured(&error),
    };
    if let Err(error) = crate::logging::init(&context) {
        return misconfigured(&error);
    }
    let workers = std::thread::available_parallelism().map_or(2, |count| count.get().clamp(2, 4));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .enable_all()
        .build();
    let runtime = match runtime {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::error!(%error, "cannot start the tokio runtime");
            return ExitCode::FAILURE;
        }
    };
    let code = runtime.block_on(run(context, build));
    // 不等 spawn_blocking 里还没结束的同步工作。
    runtime.shutdown_background();
    code
}

fn misconfigured(error: &dyn Display) -> ExitCode {
    // 日志可能还没初始化；host 会收集 stderr。
    eprintln!("module cannot start: {error}");
    ExitCode::from(EXIT_MISCONFIGURED)
}

async fn run<M, F, Fut, E>(context: ModuleContext, build: F) -> ExitCode
where
    M: Module,
    F: FnOnce(Platform) -> Fut,
    Fut: Future<Output = Result<M, E>>,
    E: Display,
{
    let socket = match context.socket_path() {
        Ok(socket) => socket.to_path_buf(),
        Err(error) => return misconfigured(&error),
    };
    let platform = Platform::new(context);
    let _signals = platform.handle().watch_os_signals();
    let module = match build(platform.clone()).await {
        Ok(module) => Arc::new(module),
        Err(error) => {
            tracing::error!(%error, "the module could not be built");
            return ExitCode::FAILURE;
        }
    };
    let expected = &platform.context().module_id;
    if module.manifest().id != *expected {
        return misconfigured(&format!(
            "MT_MODULE_ID is `{expected}` but module.json says `{}`",
            module.manifest().id
        ));
    }
    let sdk = match Sdk::with_platform(module, platform.clone()) {
        Ok(sdk) => sdk,
        Err(error) => {
            tracing::error!(%error, "the module cannot be mounted");
            return ExitCode::from(EXIT_MISCONFIGURED);
        }
    };
    let activate = async {
        let _watch = sdk.activate().await;
        std::future::pending::<Infallible>().await
    };
    let served = tokio::select! {
        biased;
        served = sdk.serve_uds(ServeOptions::new(socket)) => served,
        never = activate => match never {},
    };
    platform.tasks().wait_idle(TASK_GRACE).await;
    match served {
        Ok(_) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(%error, "the module stopped unexpectedly");
            ExitCode::FAILURE
        }
    }
}
