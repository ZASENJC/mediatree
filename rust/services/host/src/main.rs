//! `mt-host`: the container's PID 1.
//!
//! Alone it is the launcher, which chooses a version and starts that version's
//! `mt-host supervise`; `mt-host reset-admin [用户名]` replaces the administrator account,
//! and `mt-host ready` tells whether every module works.

#![forbid(unsafe_code)]

use std::process::ExitCode;

use host::bootstrap::{places, BootstrapConfig};
use host::launcher::{SUPERVISE, UNUSABLE};
use host::logs::{say, LogLevel};
use host::service::Failure;

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match arguments[..] {
        [] => launch(),
        [SUPERVISE] => supervise(),
        ["reset-admin"] => reset_admin(None),
        ["reset-admin", name] => reset_admin(Some(name)),
        ["ready", ref ignored @ ..] => ready(ignored),
        _ => refuse(
            "用法：mt-host [reset-admin [用户名]]（密码从标准输入读取）；mt-host ready 查看各模块是否就绪",
        ),
    }
}

fn launch() -> ExitCode {
    let places = match places() {
        Ok(places) => places,
        Err(error) => return fail(&error.to_string()),
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    match runtime.map(|runtime| runtime.block_on(host::launcher::run(places))) {
        Ok(Ok(status)) => ExitCode::from(status),
        Ok(Err(reason)) => fail(&reason),
        Err(error) => no_runtime(&error),
    }
}

fn supervise() -> ExitCode {
    let config = match BootstrapConfig::from_env() {
        Ok(config) => config,
        Err(error) => return fail(&error.to_string()),
    };
    let runtime = tokio::runtime::Runtime::new();
    match runtime.map(|runtime| runtime.block_on(host::service::serve(config))) {
        Ok(Ok(())) => ExitCode::SUCCESS,
        Ok(Err(Failure::Broken(reason))) => fail(&reason),
        Ok(Err(Failure::Unusable(reason))) => {
            let _ = fail(&reason);
            ExitCode::from(UNUSABLE)
        }
        Err(error) => no_runtime(&error),
    }
}

fn ready(ignored: &[&str]) -> ExitCode {
    let image = match places() {
        Ok(places) => places.base_dir,
        Err(error) => return refuse(&error.to_string()),
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    let run_root = std::env::var_os("MT_RUN_ROOT").filter(|root| !root.is_empty());
    let run_root = run_root.as_deref().map(std::path::Path::new);
    match runtime.map(|runtime| runtime.block_on(host::ready::run(run_root, &image, ignored))) {
        Ok(Ok((status, text))) => {
            print!("{text}");
            ExitCode::from(status)
        }
        Ok(Err(reason)) => refuse(&reason),
        Err(error) => refuse(&error.to_string()),
    }
}

fn no_runtime(error: &std::io::Error) -> ExitCode {
    fail(&format!("无法启动异步运行时：{error}"))
}

/// For the container's log.
fn fail(reason: &str) -> ExitCode {
    say(LogLevel::Error, reason);
    ExitCode::from(1)
}

/// For whoever typed the command.
fn refuse(reason: &str) -> ExitCode {
    eprintln!("host: {reason}");
    ExitCode::from(1)
}

fn reset_admin(name: Option<&str>) -> ExitCode {
    let done = BootstrapConfig::from_env()
        .map_err(|error| error.to_string())
        .and_then(|config| host::reset_admin::run(name, &config));
    match done {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(reason) => refuse(&reason),
    }
}
