//! A runnable example module: the C3 acceptance artifact.
//!
//! ```text
//! # in-process, no socket, one request, exit 0
//! cargo run -p sdk --example example_module -- --in-process
//!
//! # standalone: binds $MT_SOCKET (or the path given) and serves until Ctrl-C
//! MT_MODULE_ID=demo MT_GEN=1 \
//! MT_INTERNAL_TOKEN=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef \
//! MT_SOCKET=/tmp/mt-demo.sock \
//! cargo run -p sdk --example example_module -- --uds /tmp/mt-demo.sock
//! ```
//!
//! The two modes share one module object and one router ([`sdk::Sdk::mount`] and
//! [`sdk::Sdk::serve_uds`]), so running this example both ways is a manual version of
//! what `tests/in_process.rs` and `tests/uds.rs` assert automatically.
//!
//! # Why an example and not a `[[bin]]`
//!
//! A binary target would be built by `cargo build --all-targets` on every machine, and
//! this crate is a library first. An example is compiled by
//! `cargo clippy --workspace --all-targets` (so it stays warning-free) without becoming
//! part of the SDK's public surface.
//!
//! # Environment
//!
//! `MT_LOG_FORMAT=json` switches the logs to JSON; the example honours it through
//! [`sdk::logging::init`], which is the same call a real module makes.

use std::sync::Arc;

use sdk::demo::DemoModule;
use sdk::{ModuleContext, Sdk, ServeOptions};

#[tokio::main]
async fn main() {
    // A real module maps an error to a non-zero exit status and one log line; there
    // is no caller that would inspect the error type, so `Box<dyn Error>` would only
    // complicate the `?` conversions below.
    if let Err(error) = run().await {
        eprintln!("example_module: {error}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let in_process = arguments.iter().any(|argument| argument == "--in-process");
    let socket_argument = arguments
        .iter()
        .position(|argument| argument == "--uds")
        .and_then(|position| arguments.get(position + 1));

    // A real module reads its context from the environment (03 §3.1). The in-process
    // mode of this example does not need a host, so it falls back to a generated
    // context: that fallback exists for the example only, never for a module.
    let context = match ModuleContext::from_env() {
        Ok(context) => context,
        Err(error) if in_process => {
            eprintln!("note: {error}; using a local context for the in-process run");
            let token = sdk::InternalToken::from_bytes(&[0x5a; 32]);
            ModuleContext::new("demo", 1, token)
        }
        Err(error) => return Err(Box::new(error)),
    };
    if let Err(error) = sdk::logging::init(&context) {
        eprintln!("note: logging not initialised: {error}");
    }

    let module = DemoModule::shared(sdk::demo::example_manifest());
    let sdk = Sdk::new(module, context.clone())?;
    sdk.handle().mark_ready();

    if in_process {
        // One request through the same layer stack, then exit.
        use tower::ServiceExt as _;
        let mounted = sdk.mount();
        let request = axum::http::Request::builder()
            .method("GET")
            .uri("/api/demo/ping")
            .header(sdk::INTERNAL_TOKEN_HEADER, context.internal_token.expose())
            .body(axum::body::Body::empty())?;
        let response = mounted.oneshot(request).await?;
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
        println!("in-process: {status} {}", String::from_utf8_lossy(&body));
        return Ok(());
    }

    let socket = match socket_argument {
        Some(path) => std::path::PathBuf::from(path),
        None => context.socket_path()?.to_path_buf(),
    };
    let sdk = Arc::new(sdk);
    // 04 §1: a `SIGTERM` must become a graceful shutdown, not an abrupt kill. The
    // handle has to stay alive for as long as the process serves.
    let signals = sdk.handle().watch_os_signals();
    let exit = sdk.serve_uds(ServeOptions::new(socket)).await?;
    let signal = signals.await.ok();
    println!(
        "standalone: stopped ({}{})",
        exit.as_str(),
        signal.map_or_else(String::new, |signal| format!(", {}", signal.as_str()))
    );
    Ok(())
}
