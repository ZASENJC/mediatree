//! Writes a real `hot_swaps` row through the **production** path, for the C4b
//! acceptance run (`cargo run -p host --example record_swap -- <dir>`).
//!
//! # Why an example and not only a test
//!
//! The P1 report's defect 7 was "nothing calls `Outcome::record()` /
//! `RuntimeDb::record_swap`". The fix is `host::hotswap::swap_and_record`, and the
//! only way to show it is to run it and then read the database with a tool an
//! operator would use — `sqlite3 data/runtime.db 'SELECT … FROM hot_swaps'` — rather
//! than trusting an in-process assertion. So this example leaves the `runtime.db` on
//! disk and prints its path.
//!
//! It runs a **refusal** on purpose: an unsigned package is exactly what `04 §2` row 1
//! says to record with a Chinese reason, and it needs no signing key, so the command
//! in the acceptance report is reproducible by anyone.

use std::sync::Mutex;

use host::hotswap::{swap_and_record, RecordingSwitcher, Stage};
use host::runtime_db::RuntimeDb;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = match std::env::args().nth(1) {
        Some(value) => std::path::PathBuf::from(value),
        None => std::env::temp_dir().join("mediatree-c4b-record-swap"),
    };
    std::fs::create_dir_all(&dir)?;

    // One staged module, `data/modules/catalog/<sha>/module.json`, with no signature:
    // `04 §2` step 2 refuses it, and that refusal is the row.
    let stage = Stage::new(&dir.join("modules"), "catalog", &"a".repeat(64))?;
    std::fs::create_dir_all(stage.directory.join("bin"))?;
    let manifest = serde_json::json!({
        "schema": 1,
        "id": "catalog",
        "kind": "native-module",
        "version": "1.3.00",
        "platform": ["linux-amd64"],
        "entry": "bin/mod-catalog",
        "protocol": { "ipc": "http1-uds@1", "contracts": ">=1.0.0, <2.0.0", "sdk": "1" },
        "provides": ["catalog.read@1"],
        "requires": [],
        "routes": [],
        "events": { "publish": [], "subscribe": [] },
        "storage": { "read": {}, "commands": [] },
        "permissions": { "fs": [], "net": [], "exec": [] },
        "config_keys": [],
        "state_version": 1,
        "resources": { "rss_soft_mb": 128 },
        "health": { "ready_timeout_ms": 10000 },
        "drain": { "mode": "requests", "timeout_ms": 30000 },
        "hot_swap": "allowed",
        "files": []
        // No `signature` member at all: `03 §2` allows that only for a local
        // development build, and `04 §2` step 2 refuses it with the Chinese
        // "签名校验失败" wording — which is the row this example records.
    });
    std::fs::write(
        stage.manifest_path(),
        serde_json::to_string_pretty(&manifest)?,
    )?;
    std::fs::write(
        stage.directory.join("bin/mod-catalog"),
        b"#!/bin/sh\nexit 0\n",
    )?;

    let runtime = Mutex::new(RuntimeDb::open(&dir)?);
    let engine = host::hotswap::Engine::new(
        std::sync::Arc::new(host::hotswap::ProcessLauncher),
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        dir.join("run"),
        dir.join("modules"),
        dir.clone(),
    );
    // An empty trust store refuses every signature, which is the point: the refusal
    // is what the row must describe.
    let policy = host::hotswap::Policy::trusting(host::hotswap::TrustedKeys::empty());
    let outcome = swap_and_record(
        &engine,
        &runtime,
        &stage,
        None,
        &policy,
        &RecordingSwitcher::new(),
    )
    .await;
    println!("outcome = {:?}", outcome.reason());

    {
        let runtime = runtime
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for row in runtime.swaps()? {
            println!(
                "hot_swaps#{} module={} {}→{} version={} sha={} outcome={} reason={}",
                row.id,
                row.module,
                row.from_generation
                    .map_or_else(|| "-".to_string(), |value| value.to_string()),
                row.to_generation,
                row.version,
                row.package_sha256,
                row.outcome.as_str(),
                row.reason.unwrap_or_default()
            );
        }
    }
    println!("runtime.db = {}", dir.join("runtime.db").display());
    Ok(())
}
