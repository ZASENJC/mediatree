//! Finding the build artifacts the demo drives.
//!
//! # Why this is not `repo.join("rust/target/debug/…")`
//!
//! `_gates/P1.md` v1 hard-coded `rust/target/debug/mt-host` and
//! `rust/target/debug/plugin-runner`. That works only when the workspace is built
//! with the default target directory. It breaks — silently turning 1.7 and 1.8 into
//! `未实现` — as soon as a card builds somewhere else, which is what every parallel
//! worktree does (`CARGO_TARGET_DIR=/tmp/<lane>/target`) and what the repository's own
//! README suggests for the demo (`CARGO_TARGET_DIR=../../target`).
//!
//! Resolution order, so the answer is reproducible from the evidence alone:
//!
//! 1. `MT_DEMO_BIN_DIR` — an explicit override for a hand run;
//! 2. `CARGO_TARGET_DIR` in the environment, plus `target/` next to `rust/`;
//! 3. `<repo>/rust/target`;
//! 4. the binary's own directory (the demo may be copied next to a staged module).
//!
//! Each candidate is checked for the specific file, so a half-built tree resolves
//! per-artifact rather than all-or-nothing. The resolved paths are printed in the run
//! header, which is what makes "1.7 failed because the wasm was not built" different
//! from "1.7 failed because the loader is broken".

use std::path::{Path, PathBuf};

/// Every directory that may hold a workspace build.
#[must_use]
pub fn candidates(repo: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    if let Ok(explicit) = std::env::var("MT_DEMO_BIN_DIR") {
        out.push(PathBuf::from(explicit));
    }
    if let Ok(target) = std::env::var("CARGO_TARGET_DIR") {
        let path = PathBuf::from(&target);
        out.push(path.join("debug"));
        // `CARGO_TARGET_DIR=../../target` is relative to the crate directory.
        out.push(repo.join("rust/tools/demo-p1").join(&target).join("debug"));
        out.push(repo.join("rust").join(&target).join("debug"));
    }
    out.push(repo.join("rust/target/debug"));
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            out.push(parent.to_path_buf());
        }
    }
    out
}

/// The first `candidate/<name>` that exists and is a file.
#[must_use]
pub fn find_binary(repo: &Path, name: &str) -> Option<PathBuf> {
    for directory in candidates(repo) {
        let path = directory.join(name);
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

/// The `plugin_bangumi.wasm` a `plugin-runner` hosts.
///
/// `rust/plugins/bangumi` is its own workspace (a `cdylib` for `wasm32-wasip2`), so
/// its target directory is *not* the workspace's: it is `<that crate>/target` unless
/// `CARGO_TARGET_DIR` was exported, in which case it is
/// `$CARGO_TARGET_DIR/wasm32-wasip2/release/`.
#[must_use]
pub fn bangumi_wasm(repo: &Path) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(explicit) = std::env::var("MT_DEMO_BANGUMI_WASM") {
        candidates.push(PathBuf::from(explicit));
    }
    if let Ok(target) = std::env::var("CARGO_TARGET_DIR") {
        let path = PathBuf::from(&target);
        candidates.push(path.join("wasm32-wasip2/release/plugin_bangumi.wasm"));
        candidates.push(
            repo.join("rust/tools/demo-p1")
                .join(&path)
                .join("wasm32-wasip2/release/plugin_bangumi.wasm"),
        );
        candidates.push(
            repo.join("rust")
                .join(&path)
                .join("wasm32-wasip2/release/plugin_bangumi.wasm"),
        );
    }
    // The demo binary itself lives in a target directory
    // (`<target>/debug/demo-p1`), and a run that built the plugin with the same
    // `CARGO_TARGET_DIR` left the component at `<target>/wasm32-wasip2/release/`.
    // Deriving it from `current_exe` keeps `demo-p1 run` working in a worktree that
    // used `CARGO_TARGET_DIR=/tmp/<lane>/target` without exporting the variable.
    if let Ok(exe) = std::env::current_exe() {
        if let Some(debug) = exe.parent() {
            if let Some(target) = debug.parent() {
                candidates.push(target.join("wasm32-wasip2/release/plugin_bangumi.wasm"));
            }
        }
    }
    candidates
        .push(repo.join("rust/plugins/bangumi/target/wasm32-wasip2/release/plugin_bangumi.wasm"));
    candidates.push(repo.join("rust/target/wasm32-wasip2/release/plugin_bangumi.wasm"));
    candidates.into_iter().find(|path| path.is_file())
}

/// Renders the resolution result once, for the run header and the report.
#[must_use]
pub fn describe(repo: &Path) -> String {
    let mut text = String::new();
    for name in [
        "mt-host",
        "mt-gateway",
        "mt-storaged",
        "mod-catalog",
        "mt-plugin-runner",
        "plugin-runner",
    ] {
        let found = find_binary(repo, name);
        text.push_str(&format!(
            "{name:<18} {}\n",
            found
                .as_ref()
                .map_or_else(|| "<未找到>".to_string(), |path| path.display().to_string())
        ));
    }
    text.push_str(&format!(
        "plugin_bangumi.wasm {}\n",
        bangumi_wasm(repo)
            .as_ref()
            .map_or_else(|| "<未找到>".to_string(), |path| path.display().to_string())
    ));
    text.push_str("搜索目录：\n");
    for directory in candidates(repo) {
        text.push_str(&format!(
            "  {}（{}）\n",
            directory.display(),
            if directory.is_dir() {
                "存在"
            } else {
                "不存在"
            }
        ));
    }
    text
}

/// Cargo's target directory, resolved for a message that tells a reader what to do.
///
/// Kept here rather than repeated in three error strings: the hint has to name the
/// same path the resolver searched, or it sends the reader to a directory the demo
/// never looks at.
#[must_use]
pub fn build_hint(repo: &Path) -> String {
    format!(
        "先在 {} 里构建（README 的 Building it）：`cd rust && PATH=\"$HOME/.cargo/bin:$PATH\" \
         cargo build --workspace`，插件侧 `cd rust/plugins/bangumi && PATH=\"$HOME/.cargo/bin:$PATH\" \
         cargo build --target wasm32-wasip2 --release`；也可以用 MT_DEMO_BIN_DIR / \
         CARGO_TARGET_DIR 指向已有的产物",
        repo.display()
    )
}
