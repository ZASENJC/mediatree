//! Module discovery and the probe loop (task card C4b; `02 §1`, `03 §3.1`, `04 §1`).
//!
//! # What was missing, and why nothing else worked
//!
//! [`crate::supervisor`] is the state machine and it is correct: it spawns a child,
//! applies `03 §3.1`'s environment, watches exits, backs off and trips the breaker.
//! But the P1 gate measured what the shipped `mt-host` **did**, and the answer was
//! "nothing": `Supervisor::declare`, `record_ready_probe` and `record_exit` had no
//! production caller at all, so `/api/modules` was permanently `{"modules":[]}` and
//! `ps --ppid <host-pid>` was empty (`lanes/_gates/P1.md` §3, defects 1 and the
//! 1.2/1.3 assertions).
//!
//! This module is that caller. It is deliberately the *only* one: the supervisor
//! still decides every transition, and everything here is "what the process tree
//! looks like", nothing about *why* a module moved between states.
//!
//! # Discovery
//!
//! `02 §5` puts the deployed modules under `data/modules/<id>/<sha>/`, one directory
//! per application package, with `module.json` at its root and `entry` (usually
//! `bin/mod-<id>`) relative to it. A discovery pass therefore:
//!
//! 1. lists `data/modules/<id>/`, skipping `.incoming` (the staging scratch
//!    directory `04 §2` step 1 uses) and every directory without `module.json`;
//! 2. for each module id, picks **one** stage: the most recently modified, because
//!    `04 §2` step 8 keeps the previous stage around for rollback and the newest one
//!    is what a package upgrade means;
//! 3. reads and validates that `module.json` with `contracts::ModuleManifest`, and
//!    refuses (with a log line) a document that is invalid rather than starting a
//!    module whose manifest the gateway cannot trust;
//! 4. resolves `entry` inside the stage directory, and requires it to be a file.
//!
//! A module whose directory is unusable is **reported and skipped**, never fatal:
//! one broken package must not stop the host from serving the other eleven
//! (`02 §4`'s whole point is that a module failing is a degraded feature, not a
//! dead process).
//!
//! # The three loops
//!
//! | loop | interval | what it drives |
//! |---|---|---|
//! | readiness | [`READY_PROBE_INTERVAL`] (2 s) | `GET /internal/ready` → `Supervisor::record_ready_probe`, so three consecutive failures really do mean `degraded` (`04 §1`) |
//! | exit watch | [`EXIT_POLL_INTERVAL`] (250 ms) | `Child::try_wait` → `Supervisor::record_exit`, so a `kill -9` really does back the module off and restart it |
//! | startup | once | `declare` every module, then `start` it at `gen = 1` |
//!
//! The readiness probe is **not** run for a module the supervisor says is not
//! running: probing a socket whose process is gone would count three timeouts and
//! blame a module that is already in `crashloop`.
//!
//! # Why polling instead of `wait()` per child
//!
//! `ModuleProcess::wait` borrows the child mutably, and the slot owns it under the
//! supervisor's mutex; a task blocked on `wait()` would hold that borrow for the
//! module's whole lifetime, which is exactly the "one task per module for hours"
//! shape `06 §5`'s resource rule is about. [`tokio::process::Child::try_wait`] is
//! non-blocking by design, and 250 ms of latency on "the module died" is far inside
//! the 1 s `04 §7` deadline for the gateway's 503 (the gateway learns from the
//! route table, not from this loop).

use std::path::{Path, PathBuf};
use std::time::Duration;

use contracts::manifest::ModuleManifest;

use crate::capabilities::Registry;
use crate::lifecycle::Policy;
use crate::supervisor::{ModuleSpec, Supervisor};

/// How often the host polls a child for its exit.
///
/// Chosen against `04 §7`'s "1 秒内返回 503": the supervisor's own `record_exit`
/// has to have run before the 1 s deadline for the *restart* assertion (3.3) to be
/// meaningful, and 250 ms leaves three polls inside it.
pub const EXIT_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// How long the readiness probe waits for one `/internal/ready`.
///
/// `03 §2`'s `health.ready_timeout_ms` is the module's *start-up* budget (10 s); a
/// running module that answers slower than this is a failure, not a slow start.
pub const READY_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// The staging scratch directory under `data/modules/` (`04 §2` step 1).
///
/// Taken from [`crate::hotswap::package::INCOMING`] rather than spelled again: a
/// second literal here is exactly how a host ends up declaring a module from a
/// half-written package. `stage_package` extracts into `data/modules/.incoming/<sha>/`
/// and only renames into `data/modules/<id>/<sha>/` once every member passed
/// validation, so this subtree is never a stage.
const INCOMING: &str = crate::hotswap::package::INCOMING;

/// One discovered module, ready to be declared and started.
#[derive(Debug, Clone)]
pub struct Discovered {
    /// The validated manifest.
    pub manifest: ModuleManifest,
    /// The absolute path of `entry` inside the stage directory.
    pub program: PathBuf,
    /// The stage it came from, for a log line.
    pub stage: PathBuf,
}

impl Discovered {
    /// The `ModuleSpec` the supervisor needs.
    #[must_use]
    pub fn spec(&self) -> ModuleSpec {
        ModuleSpec::new(
            self.manifest.clone(),
            self.program.clone(),
            policy_for(&self.manifest),
        )
    }
}

/// `04 §1`: 内置核心服务只做退避重启，**不会**进入 `disabled`.
///
/// The manifest's `kind` is the single source of truth for "is this a core
/// service", so a package cannot grant itself the exemption by being installed in
/// a different directory.
#[must_use]
pub fn policy_for(manifest: &ModuleManifest) -> Policy {
    if manifest.kind == contracts::manifest::ModuleKind::CoreService {
        Policy::CoreService
    } else {
        Policy::Supervised
    }
}

/// Why discovery could not read `data/modules`.
#[derive(Debug)]
pub struct DiscoveryError {
    /// What went wrong, in an operator's terms.
    pub detail: String,
}

impl std::fmt::Display for DiscoveryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.detail)
    }
}

impl std::error::Error for DiscoveryError {}

/// The outcome of one discovery pass.
#[derive(Debug, Default)]
pub struct Discovery {
    /// Modules that can be declared and started.
    pub modules: Vec<Discovered>,
    /// Modules that were found and refused, with the reason. Reported, never fatal.
    pub skipped: Vec<(String, String)>,
}

/// Scans `data/modules/*/module.json` and returns the newest usable stage of each.
///
/// `modules_root` is `data/modules` (`02 §5`). A **missing** directory is not an
/// error: a fresh install has no modules until the first package is unpacked, and an
/// empty `data/modules` is a legitimate "nothing to supervise" state that P1's
/// `/api/modules` = `{"modules":[]}` measures.
///
/// # Errors
///
/// [`DiscoveryError`] only when `modules_root` exists and cannot be listed. A single
/// module directory that cannot be read is reported in [`Discovery::skipped`], since
/// one bad package must not take the process tree down.
pub fn discover(modules_root: &Path) -> Result<Discovery, DiscoveryError> {
    let mut discovery = Discovery::default();
    let entries = match std::fs::read_dir(modules_root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(discovery),
        Err(error) => {
            return Err(DiscoveryError {
                detail: format!("无法读取 {}：{error}", modules_root.display()),
            })
        }
    };

    let mut ids: Vec<String> = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else { continue };
        if !entry.path().is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if name == INCOMING {
            // `data/modules/.incoming/<sha>/` is the scratch tree an extraction is
            // still filling (`04 §2` step 1). Reading it would declare a module from
            // a half-written package.
            continue;
        }
        ids.push(name);
    }
    // `read_dir` order is filesystem order; sorting makes the start-up order (and
    // therefore the log) reproducible, and the supervisor's `shutdown` order already
    // spells out the important ids explicitly.
    ids.sort();

    for id in ids {
        // Two legitimate layouts, both under `data/modules/<id>/`:
        //
        // * `<id>/<sha>/module.json` — what `04 §2` step 1 produces when the updater
        //   unpacks an application package (`stage_package` renames
        //   `modules/<id>/` to `data/modules/<id>/<sha>/`);
        // * `<id>/module.json` — the shape `05 §7` prints for a package, and what an
        //   entrypoint that copies `modules/` straight into `data/` leaves behind.
        //
        // Checking the flat form first keeps a packaged install working without an
        // unpack step, which is the case a development tree uses.
        if modules_root.join(&id).join("module.json").is_file() {
            match load(&id, &modules_root.join(&id)) {
                Ok(module) => discovery.modules.push(module),
                Err(reason) => discovery.skipped.push((id, reason)),
            }
            continue;
        }
        match newest_stage(&modules_root.join(&id)) {
            Ok(Some(stage)) => match load(&id, &stage) {
                Ok(module) => discovery.modules.push(module),
                Err(reason) => discovery.skipped.push((id, reason)),
            },
            Ok(None) => discovery.skipped.push((
                id.clone(),
                format!(
                    "{} 下没有可用的代次目录（每个 package 需要 <sha>/module.json）",
                    modules_root.join(&id).display()
                ),
            )),
            Err(reason) => discovery.skipped.push((id, reason)),
        }
    }
    Ok(discovery)
}

/// The most recently modified stage directory under `data/modules/<id>/`.
///
/// Modification time rather than the hash: `04 §2` step 8 keeps the previous stage
/// for rollback and the two have unrelated names. A directory with no `module.json`
/// is not a stage and is ignored, so a stray file left by a killed extraction cannot
/// shadow the real one.
fn newest_stage(module_root: &Path) -> Result<Option<PathBuf>, String> {
    let entries = std::fs::read_dir(module_root)
        .map_err(|error| format!("无法读取模块目录 {}：{error}", module_root.display()))?;
    let mut candidates: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() || !path.join("module.json").is_file() {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        candidates.push((modified, path));
    }
    // Newest first; the path breaks a tie so two stages extracted in the same
    // filesystem tick still resolve deterministically.
    candidates.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| right.1.cmp(&left.1)));
    Ok(candidates.into_iter().next().map(|(_, path)| path))
}

/// Reads and validates one stage's `module.json`, resolving `entry` inside it.
fn load(id: &str, stage: &Path) -> Result<Discovered, String> {
    let manifest_path = stage.join("module.json");
    let text = std::fs::read_to_string(&manifest_path)
        .map_err(|error| format!("无法读取 {}：{error}", manifest_path.display()))?;
    let manifest = ModuleManifest::from_json(&text).map_err(|error| {
        format!(
            "{} 不是有效的 module.json：{error}",
            manifest_path.display()
        )
    })?;
    if manifest.id != id {
        return Err(format!(
            "{} 的 id 是 {:?}，与目录名 {id:?} 不一致",
            manifest_path.display(),
            manifest.id
        ));
    }
    let program = resolve_entry(stage, &manifest.entry)?;
    Ok(Discovered {
        manifest,
        program,
        stage: stage.to_path_buf(),
    })
}

/// Resolves `entry` inside `stage`, refusing anything that is not a plain relative
/// path or does not exist.
///
/// The containment rule is the same one `mt_fs::Root` applies and the same one
/// `hotswap::staging::Stage::entry_path` applies for a swap: `entry` is relative to
/// the module directory (`03 §2`), so an absolute path or a `..` component is a
/// packaging error, not a path to follow.
///
/// # Errors
///
/// A Chinese reason naming the entry, for the `skipped` list.
pub fn resolve_entry(stage: &Path, entry: &str) -> Result<PathBuf, String> {
    let relative = Path::new(entry);
    if relative.is_absolute() {
        return Err(format!("entry {entry:?} 必须是相对路径（03 §2）"));
    }
    if relative
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return Err(format!("entry {entry:?} 不能包含 `..`"));
    }
    let program = stage.join(relative);
    if !program.is_file() {
        return Err(format!(
            "entry 指向的文件不存在：{}（03 §2 要求 entry 是模块目录内的相对路径）",
            program.display()
        ));
    }
    Ok(program)
}

/// Declares and starts every discovered module at generation 1.
///
/// Returns the ids that were declared, in the order they were started, so `main` can
/// log one line per module and the caller can assert on the count. A module that
/// fails to spawn is **already** `crashloop` in the supervisor (its spawn failure
/// goes through the same breaker as a crash), so this returns no `Err`: the process
/// tree is allowed to be partially up, which is what `02 §4`'s degradation table
/// describes.
pub async fn start_all(supervisor: &Supervisor, discovery: &Discovery) -> Vec<String> {
    let mut started = Vec::new();
    for module in &discovery.modules {
        let id = module.manifest.id.clone();
        supervisor.declare(module.spec()).await;
        match supervisor.start(&id).await {
            Ok(generation) => {
                eprintln!(
                    "host: 启动模块 {id}（gen {generation}，{}，stage {}）",
                    module.manifest.kind.as_str(),
                    module.stage.display()
                );
                started.push(id);
            }
            Err(error) => {
                // Not fatal and not silent: the slot is already `crashloop`, the
                // breaker is counting, and `/api/modules` will show the reason.
                eprintln!("host: 模块 {id} 启动失败：{error}");
                started.push(id);
            }
        }
    }
    started
}

/// Registers every discovered manifest in the capability registry.
///
/// `02 §3.1` resolves capabilities across the whole set of manifests, so this runs
/// once after discovery and before any start: a module that requires `config.read@1`
/// must be able to resolve it at the moment it mounts. A cycle is reported and the
/// participating modules are *not* registered, because `02 §3.1` says "发现循环就拒绝
/// 启动相关模块" — an unregistered module has no capabilities, so nothing can depend
/// on the cycle.
pub fn register_capabilities(registry: &mut Registry, discovery: &Discovery) -> Vec<String> {
    let mut problems: Vec<String> = Vec::new();
    for module in &discovery.modules {
        if let Err(error) = registry.register_manifest(&module.manifest) {
            problems.push(format!("{}：{error}", module.manifest.id));
        }
    }
    let cycles = registry.detect_cycles();
    for cycle in &cycles {
        problems.push(format!("能力依赖成环：{cycle}"));
    }
    problems
}

/// The readiness loop: `GET /internal/ready` every [`READY_PROBE_INTERVAL`].
///
/// This is the production caller `04 §1`'s `degraded` rule never had. One probe per
/// module per tick, sequentially: twelve modules at 2 s is six probes a second
/// against local sockets, and a sequential loop cannot open twelve connections to a
/// process that has stopped accepting.
///
/// The probe is skipped for a module the supervisor does not consider running, so a
/// dead module's `crashloop` is never overwritten by a `degraded` that came from
/// three timeouts against a socket nobody bound.
pub async fn probe_loop(supervisor: Supervisor, interval: Duration) {
    let token = supervisor.internal_token().to_string();
    let run_root = supervisor.paths().run_root.clone();
    loop {
        tokio::time::sleep(interval).await;
        let statuses = supervisor.statuses().await;
        for status in statuses {
            if !status.state.is_running() {
                continue;
            }
            let socket = crate::capabilities::socket_path(&run_root, &status.id, status.generation);
            let healthy = probe_once(&socket, &token).await;
            supervisor.record_ready_probe(&status.id, healthy).await;
        }
    }
}

/// One `/internal/ready` probe. A missing socket, a refused connection, a timeout and
/// a non-200 answer are all "not ready" for `04 §1`'s purpose.
async fn probe_once(socket: &Path, token: &str) -> bool {
    match tokio::time::timeout(
        READY_PROBE_TIMEOUT,
        crate::hotswap::process::probe_ready(socket, token),
    )
    .await
    {
        Ok(Ok(response)) => response.status == 200,
        Ok(Err(_)) | Err(_) => false,
    }
}

/// The exit watch: polls every live child and reports a death to the supervisor.
///
/// `record_exit` is what turns "the process disappeared" into `04 §1`'s backoff
/// ladder and, eventually, the breaker. Without this loop a `kill -9` leaves the
/// module looking `ready` forever: nothing else in the host asks the OS about the
/// child.
pub async fn exit_watch(supervisor: Supervisor, interval: Duration) {
    loop {
        tokio::time::sleep(interval).await;
        let statuses = supervisor.statuses().await;
        for status in statuses {
            if !status.state.is_running() {
                continue;
            }
            let Some(code) = supervisor.poll_exit(&status.id).await else {
                continue;
            };
            supervisor.record_exit(&status.id, code).await;
        }
    }
}

/// Everything `main` needs to keep the process tree running.
///
/// Returned as one value so `main` cannot start a loop and forget another: the two
/// loops are the process tree, and a host without one of them is the P1 defect in a
/// new shape.
#[derive(Debug, Default)]
pub struct Running {
    /// The loop handles, dropped on shutdown by the runtime.
    pub tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Running {
    /// Stops the loops.
    ///
    /// Aborting rather than awaiting a shutdown flag: each loop only sleeps and reads
    /// supervisor state, so there is nothing to flush, and `Supervisor::shutdown`
    /// (which `main` runs next) is what actually stops the children.
    pub fn stop(self) {
        for task in self.tasks {
            task.abort();
        }
    }
}

/// Starts the readiness and exit loops.
///
/// `main` calls this after [`start_all`], so a module that is still `starting` on the
/// first tick is probed rather than skipped.
#[must_use]
pub fn start_loops(supervisor: Supervisor) -> Running {
    let readiness = {
        let supervisor = supervisor.clone();
        tokio::spawn(async move {
            probe_loop(supervisor, crate::supervisor::READY_PROBE_INTERVAL).await
        })
    };
    let exits = {
        let supervisor = supervisor.clone();
        tokio::spawn(async move { exit_watch(supervisor, EXIT_POLL_INTERVAL).await })
    };
    Running {
        tasks: vec![readiness, exits],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::manifest::{ModuleKind, MANIFEST_SCHEMA};

    /// A manifest that passes `validate()`, so the loader is exercised on a real
    /// document rather than on a struct this test built.
    fn manifest_json(id: &str, kind: &str, entry: &str) -> String {
        format!(
            r#"{{
  "schema": {MANIFEST_SCHEMA},
  "id": "{id}",
  "kind": "{kind}",
  "version": "1.2.00",
  "platform": ["linux-amd64"],
  "entry": "{entry}",
  "protocol": {{ "ipc": "http1-uds@1", "contracts": ">=1.0.0, <2.0.0", "sdk": "1" }},
  "provides": ["{id}.read@1"],
  "requires": [],
  "routes": [{{ "id": "{id}.demo", "method": "GET", "path": "/api/{id}", "auth": "app", "timeout_ms": 1000, "stream": false }}],
  "events": {{ "publish": [], "subscribe": [] }},
  "storage": {{ "read": {{}}, "commands": [] }},
  "permissions": {{ "fs": [], "net": [], "exec": [] }},
  "config_keys": [],
  "state_version": 1,
  "resources": {{ "rss_soft_mb": 128 }},
  "health": {{ "ready_timeout_ms": 10000 }},
  "drain": {{ "mode": "requests", "timeout_ms": 30000 }},
  "hot_swap": "{}",
  "files": [],
  "signature": null
}}"#,
            // `03 §2`: host and storaged are always restart-only.
            if id == "storaged" {
                "restart-only"
            } else {
                "allowed"
            }
        )
    }

    /// Writes one module stage under `modules_root/<id>/<sha>/`.
    fn write_stage(modules_root: &std::path::Path, id: &str, entry: &str) -> std::path::PathBuf {
        let stage = modules_root.join(id).join("a".repeat(64));
        std::fs::create_dir_all(stage.join("bin")).unwrap();
        std::fs::write(
            stage.join("module.json"),
            manifest_json(id, "native-module", entry),
        )
        .unwrap();
        std::fs::write(stage.join(entry), b"#!/bin/sh\n").unwrap();
        stage
    }

    #[test]
    fn a_missing_modules_directory_is_an_empty_discovery() {
        let dir = tempfile::tempdir().unwrap();
        let discovery = discover(&dir.path().join("modules")).expect("missing is fine");
        assert!(discovery.modules.is_empty());
        assert!(discovery.skipped.is_empty());
    }

    #[test]
    fn discovery_reads_every_module_and_skips_the_staging_scratch_tree() {
        let dir = tempfile::tempdir().unwrap();
        let modules = dir.path().join("modules");
        write_stage(&modules, "catalog", "bin/mod-catalog");
        write_stage(&modules, "gateway", "bin/mt-gateway");
        // `04 §2` step 1's scratch directory must never be declared.
        std::fs::create_dir_all(modules.join(INCOMING).join("b".repeat(64))).unwrap();

        let discovery = discover(&modules).expect("discovery");
        let ids: Vec<&str> = discovery
            .modules
            .iter()
            .map(|module| module.manifest.id.as_str())
            .collect();
        assert_eq!(
            ids,
            vec!["catalog", "gateway"],
            "sorted, and no `.incoming`"
        );
        assert!(discovery.skipped.is_empty());
        let catalog = &discovery.modules[0];
        assert!(catalog.program.ends_with("bin/mod-catalog"));
        assert!(catalog.program.is_file());
    }

    #[test]
    fn the_newest_stage_wins_and_an_empty_one_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let modules = dir.path().join("modules");
        let older = write_stage(&modules, "catalog", "bin/mod-catalog");
        // A newer stage, with a different hash, must win: that is what a package
        // upgrade means (`04 §2` step 8 keeps the old one for rollback).
        let newer = modules.join("catalog").join("c".repeat(64));
        std::fs::create_dir_all(newer.join("bin")).unwrap();
        std::fs::write(
            newer.join("module.json"),
            manifest_json("catalog", "native-module", "bin/mod-catalog"),
        )
        .unwrap();
        std::fs::write(newer.join("bin/mod-catalog"), b"#!/bin/sh\n").unwrap();
        // A directory with no manifest at all is not a stage.
        std::fs::create_dir_all(modules.join("catalog").join("d".repeat(64))).unwrap();

        let discovery = discover(&modules).expect("discovery");
        assert_eq!(discovery.modules.len(), 1);
        assert_eq!(
            discovery.modules[0]
                .stage
                .file_name()
                .unwrap()
                .to_str()
                .unwrap(),
            "c".repeat(64),
            "the newest complete stage wins, older={} newer={}",
            older.display(),
            newer.display()
        );
    }

    #[test]
    fn a_broken_manifest_is_reported_and_skipped_without_failing_discovery() {
        let dir = tempfile::tempdir().unwrap();
        let modules = dir.path().join("modules");
        write_stage(&modules, "catalog", "bin/mod-catalog");
        let broken = modules.join("scan").join("e".repeat(64));
        std::fs::create_dir_all(&broken).unwrap();
        std::fs::write(broken.join("module.json"), "{ not json").unwrap();

        let discovery = discover(&modules).expect("discovery must survive one bad package");
        assert_eq!(discovery.modules.len(), 1);
        assert_eq!(discovery.modules[0].manifest.id, "catalog");
        assert_eq!(discovery.skipped.len(), 1);
        assert_eq!(discovery.skipped[0].0, "scan");
        assert!(
            discovery.skipped[0].1.contains("module.json"),
            "{}",
            discovery.skipped[0].1
        );
    }

    #[test]
    fn an_id_that_disagrees_with_its_directory_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let modules = dir.path().join("modules");
        let stage = modules.join("catalog").join("a".repeat(64));
        std::fs::create_dir_all(stage.join("bin")).unwrap();
        std::fs::write(
            stage.join("module.json"),
            manifest_json("scan", "native-module", "bin/mod-scan"),
        )
        .unwrap();
        std::fs::write(stage.join("bin/mod-scan"), b"#!/bin/sh\n").unwrap();

        let discovery = discover(&modules).expect("discovery");
        assert!(discovery.modules.is_empty());
        assert!(
            discovery.skipped[0].1.contains("目录名"),
            "{:?}",
            discovery.skipped
        );
    }

    #[test]
    fn a_missing_entry_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let modules = dir.path().join("modules");
        let stage = modules.join("catalog").join("a".repeat(64));
        std::fs::create_dir_all(&stage).unwrap();
        std::fs::write(
            stage.join("module.json"),
            manifest_json("catalog", "native-module", "bin/mod-catalog"),
        )
        .unwrap();

        let discovery = discover(&modules).expect("discovery");
        assert!(discovery.modules.is_empty());
        assert!(
            discovery.skipped[0].1.contains("不存在"),
            "{:?}",
            discovery.skipped
        );
    }

    #[test]
    fn entry_containment_refuses_absolute_and_parent_paths() {
        let dir = tempfile::tempdir().unwrap();
        let stage = dir.path();
        for entry in ["/etc/passwd", "../escape", "bin/../../escape"] {
            let error = resolve_entry(stage, entry).expect_err(entry);
            assert!(
                error.contains(entry) || error.contains(".."),
                "{entry}: {error}"
            );
        }
    }

    #[test]
    fn a_core_service_is_never_disabled_and_a_native_module_is() {
        let core = ModuleManifest::from_json(&manifest_json("gateway", "core-service", "bin/x"))
            .expect("genuinely invalid: core services own routes");
        assert_eq!(core.kind, ModuleKind::CoreService);
        assert_eq!(policy_for(&core), Policy::CoreService);

        let native = ModuleManifest::from_json(&manifest_json("catalog", "native-module", "bin/x"))
            .expect("native manifest");
        assert_eq!(policy_for(&native), Policy::Supervised);
    }
}
