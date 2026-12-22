//! `mt-host`: the container's PID 1.
//!
//! `mt-host` alone supervises the installation until SIGTERM or SIGINT;
//! `mt-host reset-admin [用户名]` replaces the administrator account.
//! It exits with 0 when it was asked to stop and with 1 when it could not start.

#![forbid(unsafe_code)]

use std::process::ExitCode;

use host::bootstrap::BootstrapConfig;

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let config = match BootstrapConfig::from_env() {
        Ok(config) => config,
        Err(error) => return refuse(&error.to_string()),
    };
    match arguments[..] {
        [] => {}
        ["reset-admin"] => return reset_admin(None, &config),
        ["reset-admin", name] => return reset_admin(Some(name), &config),
        _ => return refuse("用法：mt-host [reset-admin [用户名]]（密码从标准输入读取）"),
    }
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => return refuse(&format!("无法启动异步运行时：{error}")),
    };
    match runtime.block_on(host::service::serve(config)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(reason) => refuse(&reason),
    }
}

fn refuse(reason: &str) -> ExitCode {
    eprintln!("host: {reason}");
    ExitCode::from(1)
}

fn reset_admin(name: Option<&str>, config: &BootstrapConfig) -> ExitCode {
    match host::reset_admin::run(name, config) {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(reason) => refuse(&reason),
    }
}
