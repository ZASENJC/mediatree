//! Shared harness for `plugin-runner`'s acceptance tests.
//!
//! Every test binary compiles this module separately, so an item only one of them
//! uses looks dead in the others. `dead_code` is therefore allowed here with this
//! note rather than per item (the harness is not a library).
//!
//! Three jobs:
//!
//! 1. **Build the example component.** The tests need real WebAssembly, so this
//!    runs `cargo build --target wasm32-wasip2` in
//!    `rust/plugins/examples/hello-scraper` once per test binary. When the target
//!    is not installed the tests **skip with a loud message** instead of failing:
//!    06 section 3 forbids fabricated results, so a skip must be visible, not a
//!    silent pass.
//! 2. **A scripted HTTP transport** so the network policy is driven without a
//!    socket (06 section 3 rule 13: no real network in tests).
//! 3. **A fake clock**, so cache TTL behaviour is tested without sleeping.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use plugin_runner::cache::Clock;
use plugin_runner::net::{HttpRequest, HttpResponse, Transport};

/// Path of the example plugin's crate.
pub fn example_crate_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../plugins/examples/hello-scraper")
        .canonicalize()
        .unwrap_or_else(|_| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/examples/hello-scraper")
        })
}

/// Build the example component and return the `.wasm` path, or `None` when the
/// toolchain cannot produce it.
pub fn example_wasm() -> Option<PathBuf> {
    let crate_dir = example_crate_dir();
    let wasm = crate_dir.join("target/wasm32-wasip2/release/hello_scraper.wasm");
    if wasm.is_file() {
        return Some(wasm);
    }
    let status = std::process::Command::new("cargo")
        .args(["build", "--release", "--target", "wasm32-wasip2"])
        .current_dir(&crate_dir)
        .status();
    match status {
        Ok(status) if status.success() && wasm.is_file() => Some(wasm),
        Ok(status) => {
            eprintln!(
                "SKIP: building the example plugin failed ({status}); \
                 run `rustup target add wasm32-wasip2` and \
                 `cd rust/plugins/examples/hello-scraper && cargo build --release --target wasm32-wasip2`"
            );
            None
        }
        Err(error) => {
            eprintln!(
                "SKIP: could not run cargo for the example plugin ({error}); \
                 run `rustup target add wasm32-wasip2` first"
            );
            None
        }
    }
}

/// Read the example plugin's wasm and manifest, or skip.
pub fn example_component() -> Option<(Vec<u8>, plugin_runner::Manifest)> {
    let wasm_path = example_wasm()?;
    let wasm = std::fs::read(&wasm_path).expect("read the example component");
    let manifest_path = wasm_path
        .parent()
        .and_then(|dir| dir.parent())
        .map(|_| example_crate_dir().join("plugin.json"))
        .expect("crate dir");
    let manifest = plugin_runner::Manifest::load(&manifest_path).expect("valid manifest");
    Some((wasm, manifest))
}

/// Macro that skips a test body when the example component cannot be built.
///
/// A skipped test must be *loud*: it prints the reason so the acceptance
/// transcript shows what was and was not run (06 section 3 rule 11).
#[macro_export]
macro_rules! require_component {
    () => {
        match $crate::support::example_component() {
            Some(component) => component,
            None => {
                eprintln!("SKIP: example component unavailable (see the message above)");
                return;
            }
        }
    };
}

/// A transport that replays a scripted list of responses and records every
/// request it saw.
#[derive(Debug, Default)]
pub struct ScriptedTransport {
    /// Queued responses, consumed in order.
    script: Mutex<Vec<HttpResponse>>,
    /// A response reused for every request (set by [`ScriptedTransport::always`]).
    always: Mutex<Option<HttpResponse>>,
    seen: Mutex<Vec<HttpRequest>>,
    /// When set, every request fails with this message.
    fail: Mutex<Option<String>>,
    /// Delay before answering, used by the concurrency test.
    delay: Mutex<Duration>,
}

impl ScriptedTransport {
    pub fn new(responses: Vec<HttpResponse>) -> Self {
        Self {
            script: Mutex::new(responses),
            ..Default::default()
        }
    }

    /// Always answer `status` with `body`.
    pub fn always(status: u16, body: &str) -> Arc<Self> {
        let transport = Self {
            always: Mutex::new(Some(HttpResponse {
                status,
                headers: Vec::new(),
                body: body.as_bytes().to_vec(),
            })),
            ..Default::default()
        };
        Arc::new(transport)
    }

    /// Fail every request with `message`.
    pub fn failing(message: &str) -> Arc<Self> {
        Arc::new(Self {
            fail: Mutex::new(Some(message.to_string())),
            ..Default::default()
        })
    }

    /// Slow every answer down (concurrency test).
    pub fn with_delay(millis: u64) -> Arc<Self> {
        let transport = Self {
            delay: Mutex::new(Duration::from_millis(millis)),
            always: Mutex::new(Some(json_response("{}"))),
            ..Default::default()
        };
        Arc::new(transport)
    }

    pub fn seen(&self) -> Vec<HttpRequest> {
        self.seen.lock().unwrap().clone()
    }

    pub fn seen_urls(&self) -> Vec<String> {
        self.seen().into_iter().map(|request| request.url).collect()
    }

    pub fn push(&self, response: HttpResponse) {
        self.script.lock().unwrap().push(response);
    }

    fn take_response(&self) -> Option<HttpResponse> {
        if let Some(response) = self.always.lock().unwrap().clone() {
            return Some(response);
        }
        let mut script = self.script.lock().unwrap();
        if script.is_empty() {
            None
        } else {
            Some(script.remove(0))
        }
    }
}

impl Transport for ScriptedTransport {
    fn send(&self, request: &HttpRequest, max_bytes: u64) -> Result<HttpResponse, String> {
        self.seen.lock().unwrap().push(request.clone());
        let delay = *self.delay.lock().unwrap();
        if !delay.is_zero() {
            std::thread::sleep(delay);
        }
        if let Some(error) = self.fail.lock().unwrap().clone() {
            return Err(error);
        }
        let Some(response) = self.take_response() else {
            return Err("scripted transport ran out of responses".to_string());
        };
        if response.body.len() as u64 > max_bytes {
            return Err(format!("响应体超过上限 {max_bytes} 字节"));
        }
        Ok(response)
    }
}

/// A clock the test can move.
#[derive(Debug, Default)]
pub struct FakeClock {
    now: AtomicU64,
}

impl FakeClock {
    pub fn at(seconds: u64) -> Arc<Self> {
        Arc::new(Self {
            now: AtomicU64::new(seconds),
        })
    }

    pub fn advance(&self, seconds: u64) {
        self.now.fetch_add(seconds, Ordering::SeqCst);
    }
}

impl Clock for FakeClock {
    fn now_unix(&self) -> u64 {
        self.now.load(Ordering::SeqCst)
    }
}

/// A plain 200 response with a JSON body.
pub fn json_response(body: &str) -> HttpResponse {
    HttpResponse {
        status: 200,
        headers: vec![("content-type".to_string(), "application/json".to_string())],
        body: body.as_bytes().to_vec(),
    }
}
