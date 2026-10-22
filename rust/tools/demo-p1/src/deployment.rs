//! The **deployment tree** a product host would discover: `data/modules/<id>/<sha>/`
//! with a `module.json` and the module's `bin/`.
//!
//! # Why the demo has to build one at all
//!
//! `02 §5` says the host discovers `data/modules/<id>/<sha>/`, and `05 §7` says the
//! application package ships `modules/<id>/module.json` plus
//! `modules/<id>/bin/mod-<id>`. In a deployed container that tree comes out of
//! `mediatree-app-<ver>.tar.gz`; in this repository it does not exist, because
//! `cargo xtask bundle` — the packaging step — is still a placeholder
//! (`rust/xtask/src/pack.rs`, "未实现：xtask bundle 属于 G3").
//!
//! So a gate run has two choices:
//!
//! 1. start `mt-host` against an **empty** `data/modules`, measure "零个子进程", and
//!    call that a defect in the host. That is what `_gates/P1.md` v1 did, and it is
//!    wrong: an empty directory has nothing to discover, and `Supervisor` answering
//!    `{"modules":[]}` for it is correct behaviour (`host::modules::discover`'s doc
//!    comment states the same thing).
//! 2. build the tree the way the missing G3 step would, then measure the host.
//!
//! This module is (2). It is **derived, not invented**:
//!
//! * `routes[]` is `contracts::routes::by_owner(id)` — the same table
//!   `hotswap::staging::check_routes` and `cargo xtask check-routes` compare against,
//!   so a manifest built here is exactly what a correct package would contain;
//! * the document is parsed with `contracts::ModuleManifest::from_json`, i.e. the
//!   product's own validator. A module whose manifest the product refuses is
//!   reported **with the product's Chinese error**, which is the whole point: the
//!   demo must not paper over a module that cannot be packaged.
//!
//! # The finding this module exists to make measurable
//!
//! `02 §2.1` gives `mt-storaged` "无对外路由" (`routes.yaml` has zero `storaged`
//! rows) and `02 §1` shows `plugin-runner` as a helper of `mod-metadata`, likewise
//! with no rows. But `contracts::ModuleManifest::validate` (`03 §2`,
//! `contracts/src/manifest/mod.rs:934`) requires **every** `core-service` to declare
//! at least one route:
//!
//! ```text
//! kind `core-service` must declare its routes; the host cannot activate a route
//! owner without them (03 section 1)
//! ```
//!
//! There is therefore **no valid `module.json` for `storaged` or `plugin-runner`**,
//! and `host::modules::discover` skips both. `P1` condition ① asks for
//! "host 启动 … storaged … bangumi 插件", so this is a gate-relevant defect, and the
//! honest way to report it is to let the product's validator say so in the evidence.
//!
//! Nothing in this file decides that a module is startable: [`deployment`] only
//! writes files. What starts is whatever `host::modules::discover` accepts.

use std::path::{Path, PathBuf};

use contracts::ModuleManifest;

use crate::util;

/// The four processes `07-workstreams.md` §2's P1 condition ① names, with the
/// `entry` each package would carry (`05 §7`: `bin/mod-<id>` for a native module,
/// `bin/mt-<id>` for a core service).
pub const REQUIRED: [(&str, &str); 4] = [
    ("gateway", "mt-gateway"),
    ("storaged", "mt-storaged"),
    ("catalog", "mod-catalog"),
    ("plugin-runner", "mt-plugin-runner"),
];

/// One module the deployment tree tried to make discoverable.
#[derive(Debug, Clone)]
pub struct Staged {
    /// The module id (`data/modules/<id>/`).
    pub id: String,
    /// The binary the entry names.
    pub binary: PathBuf,
    /// The stage directory that was written.
    pub stage: PathBuf,
    /// `Ok(routes)` when the product's validator accepted the manifest, `Err` with the
    /// product's own message when it did not.
    pub manifest: Result<usize, String>,
}

impl Staged {
    /// Whether the product would accept this module's manifest.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.manifest.is_ok()
    }
}

/// The whole tree plus per-module results.
#[derive(Debug, Clone, Default)]
pub struct Deployment {
    /// `data/modules`.
    pub root: PathBuf,
    /// Every id attempted, in `REQUIRED` order.
    pub staged: Vec<Staged>,
}

impl Deployment {
    /// `id → (route count | the product's refusal)`, for the evidence block.
    #[must_use]
    pub fn describe(&self) -> String {
        let mut text = String::new();
        for module in &self.staged {
            let status = match &module.manifest {
                Ok(routes) => format!("module.json 通过产品校验（{routes} 条路由）"),
                Err(reason) => format!("module.json 被产品校验拒绝：{reason}"),
            };
            text.push_str(&format!(
                "{:<14} {status}\n               stage={}\n               binary={}\n",
                module.id,
                module.stage.display(),
                module.binary.display()
            ));
        }
        text
    }
}

/// Writes the deployment tree under `<data>/modules` and copies each binary in.
///
/// `binaries` is `(id, path)` — a missing binary is recorded as an invalid module
/// with an English reason (it is an environment problem, not a product defect), so a
/// half-built checkout produces "binary missing", never a green host with no children.
///
/// # Errors
///
/// When the tree cannot be created. A module that cannot be packaged is **not** an
/// error here: it is the finding.
pub fn build(
    data_dir: &Path,
    binaries: &[(&str, Option<PathBuf>)],
    version: &str,
) -> Result<Deployment, String> {
    let root = data_dir.join("modules");
    util::ensure_dir(&root)
        .map_err(|error| format!("cannot create {}: {error}", root.display()))?;
    let mut deployment = Deployment {
        root: root.clone(),
        staged: Vec::new(),
    };

    for (id, entry) in REQUIRED {
        let Some(binary) = binaries
            .iter()
            .find(|(candidate, _)| *candidate == id)
            .and_then(|(_, path)| path.clone())
        else {
            deployment.staged.push(Staged {
                id: id.to_string(),
                binary: PathBuf::new(),
                stage: PathBuf::new(),
                manifest: Err(format!(
                    "缺少可执行文件 bin/{entry}（先跑 `cd rust && cargo build --workspace`；\
                     demo-p1 的产物发现见 README 的“Building it”）"
                )),
            });
            continue;
        };

        // `04 §2` uses the package's sha256 as the stage name; the demo uses the
        // binary's, which is the only content-addressable thing it has (the real
        // packaging step, G3, hashes the tar). It only has to be 64 hex characters so
        // that `host::modules::discover`'s layout matches `02 §5`.
        let bytes = std::fs::read(&binary)
            .map_err(|error| format!("cannot read {}: {error}", binary.display()))?;
        let sha = util::sha256_hex(&bytes);
        let stage = root.join(id).join(&sha);
        let bin_dir = stage.join("bin");
        util::ensure_dir(&bin_dir)
            .map_err(|error| format!("cannot create {}: {error}", bin_dir.display()))?;
        let target = bin_dir.join(entry);
        std::fs::copy(&binary, &target).map_err(|error| {
            format!(
                "cannot copy {} to {}: {error}",
                binary.display(),
                target.display()
            )
        })?;
        // A copy inherits the mode on unix, but say so explicitly: a non-executable
        // entry makes the supervisor's spawn fail with `EACCES`, and this is the one
        // place the demo can prevent that (`host::hotswap::ProcessLauncher` spawns the
        // path directly).
        make_executable(&target)?;

        let document = manifest_json(id, entry, version);
        let parsed = ModuleManifest::from_json(&document);
        // The document is written **whether or not** it validates.
        //
        // That is the honest arrangement: `host::modules::discover` reads
        // `module.json` itself and refuses an invalid one with its own Chinese
        // message. Not writing the file would turn "the product cannot describe this
        // module" into "the demo did not stage it", and the *host's* skip line is
        // exactly the evidence the report needs.
        util::write_file(&stage.join("module.json"), &document).map_err(|error| {
            format!(
                "cannot write {}: {error}",
                stage.join("module.json").display()
            )
        })?;
        let manifest = parsed
            .map(|manifest| manifest.routes.len())
            // The product's own message, verbatim.
            .map_err(|error| format!("{error}"));

        deployment.staged.push(Staged {
            id: id.to_string(),
            binary: target,
            stage,
            manifest,
        });
    }
    Ok(deployment)
}

/// The `module.json` a package for `id` would contain, derived from the contract.
///
/// Every field that `03 §2` requires and the contract does not carry is a documented
/// constant, not a guess:
///
/// * `kind` — `core-service` for the three platform processes, `native-module` for
///   `catalog` (`02 §2.1` / `02 §2.2`);
/// * `hot_swap` — `restart-only` for `host`/`storaged` (`03 §2`), `allowed` for the
///   rest;
/// * `protocol` — the three constants `03 §2` pins;
/// * `storage` — `catalog`'s read grants come from `03 §4`'s authorizer model; the
///   others write through the command surface and read nothing directly.
///
/// `version` is the app-package version (ADR-009: modules have no version of their
/// own).
#[must_use]
pub fn manifest_json(id: &str, entry: &str, version: &str) -> String {
    let kind = if id == "catalog" {
        "native-module"
    } else {
        "core-service"
    };
    let hot_swap = if matches!(id, "host" | "storaged") {
        "restart-only"
    } else {
        "allowed"
    };
    let routes: Vec<String> = contracts::routes::by_owner(id)
        .iter()
        .map(|row| {
            format!(
                r#"{{ "id": "{}", "method": "{}", "path": "{}", "auth": "{}", "timeout_ms": {}, "stream": {} }}"#,
                row.id,
                row.method,
                row.path,
                row.auth.as_str(),
                row.timeout_ms,
                row.stream
            )
        })
        .collect();
    let provides = match id {
        "catalog" => r#""catalog.read@1", "catalog.write@1""#,
        "gateway" => r#""gateway.read@1""#,
        "storaged" => r#""storage.write@1""#,
        "plugin-runner" => r#""plugin.host@1""#,
        _ => r#""unknown.read@1""#,
    };
    let storage = if id == "catalog" {
        r#""storage": {
    "read": {
      "movies": ["*"], "tags": ["*"], "user_data": ["*"], "categories": ["*"],
      "library_settings": ["*"], "library_passwords": ["*"],
      "folder_special_settings": ["*"], "javdb_cache": ["*"]
    },
    "commands": ["catalog.*", "lease.*"]
  },"#
        .to_string()
    } else {
        r#""storage": { "read": {}, "commands": [] },"#.to_string()
    };
    let requires = if id == "catalog" {
        r#"[{ "cap": "config.read@1" }, { "cap": "storage.write@1" }]"#
    } else if id == "storaged" {
        r#"[{ "cap": "config.read@1" }]"#
    } else {
        "[]"
    };
    format!(
        r#"{{
  "schema": 1,
  "id": "{id}",
  "kind": "{kind}",
  "version": "{version}",
  "platform": ["{os}-{arch}"],
  "entry": "bin/{entry}",
  "protocol": {{ "ipc": "http1-uds@1", "contracts": ">=1.0.0, <2.0.0", "sdk": "1" }},
  "provides": [{provides}],
  "requires": {requires},
  "routes": [{routes}],
  "events": {{ "publish": [], "subscribe": ["config.changed"] }},
  {storage}
  "permissions": {{ "fs": [], "net": [], "exec": [] }},
  "config_keys": ["media_root", "data_dir"],
  "state_version": 1,
  "resources": {{ "rss_soft_mb": 128 }},
  "health": {{ "ready_timeout_ms": 10000 }},
  "drain": {{ "mode": "requests", "timeout_ms": 30000 }},
  "hot_swap": "{hot_swap}",
  "files": []
}}"#,
        os = std::env::consts::OS,
        arch = std::env::consts::ARCH,
        routes = routes.join(",\n    "),
    )
}

/// `chmod 0755` on a staged entry.
///
/// `host::hotswap::ProcessLauncher` spawns the path directly, and `host::modules`
/// resolves `entry` to a file that must be executable; a copy the demo made keeps its
/// mode, so this only ever matters when the source was not executable.
fn make_executable(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let metadata = std::fs::metadata(path)
            .map_err(|error| format!("cannot stat {}: {error}", path.display()))?;
        let mut permissions = metadata.permissions();
        if permissions.mode() & 0o111 == 0 {
            permissions.set_mode(0o755);
            std::fs::set_permissions(path, permissions)
                .map_err(|error| format!("cannot chmod {}: {error}", path.display()))?;
        }
    }
    Ok(())
}

/// The bangumi plugin, installed where `plugin-runner` expects it.
///
/// `mt-plugin-runner` reads `MT_PLUGIN_MANIFEST`, defaulting to
/// `data/plugins/<id>/plugin.json` (`services/plugin-runner/src/module.rs`). `05 §6`
/// puts the plugin under `plugins/<name>/<ver>/plugin.wasm`, which is what an
/// application package unpacks; the demo lays it out the same way so a started
/// `plugin-runner` is hosting the real component rather than failing on a missing
/// manifest.
///
/// # Errors
///
/// When the manifest or the component is missing — an environment problem, reported
/// by the caller.
pub fn install_bangumi(data_dir: &Path, repo: &Path) -> Result<(PathBuf, PathBuf), String> {
    let manifest = repo.join("rust/plugins/bangumi/plugin.json");
    let wasm = crate::artifacts::bangumi_wasm(repo).ok_or_else(|| {
        format!(
            "找不到 plugin_bangumi.wasm（先跑 `cd rust/plugins/bangumi && \
                 cargo build --target wasm32-wasip2 --release`；demo-p1 也会看 \
                 CARGO_TARGET_DIR）"
        )
    })?;
    let target = data_dir.join("plugins/bangumi");
    util::ensure_dir(&target)
        .map_err(|error| format!("cannot create {}: {error}", target.display()))?;
    let manifest_target = target.join("plugin.json");
    let wasm_target = target.join("plugin_bangumi.wasm");
    std::fs::copy(&manifest, &manifest_target).map_err(|error| {
        format!(
            "cannot copy {} to {}: {error}",
            manifest.display(),
            manifest_target.display()
        )
    })?;
    std::fs::copy(&wasm, &wasm_target).map_err(|error| {
        format!(
            "cannot copy {} to {}: {error}",
            wasm.display(),
            wasm_target.display()
        )
    })?;
    Ok((manifest_target, wasm_target))
}
