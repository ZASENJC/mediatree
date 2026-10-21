//! Step 1 (staging) and step 2 (validation) of `04 §2`.
//!
//! ```text
//! 1. 暂存   updater 下载应用包 → 解压到 data/modules/<id>/<sha>/
//! 2. 校验   ed25519 签名 → files[].sha256 → manifest schema →
//!           protocol.contracts / sdk 兼容性 → routes 与 contracts/routes.yaml 一致 → state_version 相同
//! ```
//!
//! # The two halves
//!
//! [`Stage`] is a **path**, not a process: `data/modules/<id>/<sha>/` where `<sha>` is
//! the SHA-256 of the application package the module came out of (`02 §5`). Two
//! properties follow from making it a path, and both matter:
//!
//! * **Step 8 is a no-op.** "旧代次的文件保留到"有一个更新的版本成功激活"为止" needs the
//!   files to be addressable by version, and a directory named after the package hash
//!   is exactly that. Nothing is copied, so nothing has to be kept alive by hand.
//! * **A retried download lands on the same directory.** The same package produces the
//!   same hash, so a second `stage()` is idempotent rather than a second copy.
//!
//! [`validate`] is **pure over a directory**: it reads files and returns a
//! [`Validated`] or a [`ValidationFailure`]. It launches nothing and swaps nothing, so
//! every one of `04 §2`'s step-2 refusals is unit-testable, and the engine's step
//! ordering is visible in one function.
//!
//! # The six checks, in the order `04 §2` lists them, and why that order
//!
//! | # | check | refuses |
//! |---|---|---|
//! | 1 | ed25519 signature over the JCS form | a manifest nobody signed, or one edited after signing |
//! | 2 | `files[].sha256` | a package whose bytes are not the ones that were signed |
//! | 3 | manifest schema (`ModuleManifest::validate`) | a structurally invalid `module.json` |
//! | 4 | `protocol.contracts` / `protocol.sdk` | a module built for a different IPC generation |
//! | 5 | `routes` == `contracts/routes.yaml` for this owner | a module claiming a route it does not own, or claiming a public one |
//! | 6 | `state_version` equality with the generation being replaced | a swap that would hand a new generation state it cannot read |
//!
//! Checks 1 and 2 come first because they are the only two that make the rest
//! meaningful: verifying a `module.json` that an attacker wrote is theatre, and hashing
//! files that were never signed proves integrity against corruption only. Check 5 runs
//! after 3 because a manifest that fails validation has no trustworthy `routes` list to
//! compare.
//!
//! # What is deliberately *not* accepted
//!
//! An unsigned manifest. `03 §2` allows `signature` to be absent "only for a local
//! development build", and such a build is `restart-only` by definition: the host must
//! not be able to hot swap a module whose bytes nobody vouched for, because the
//! staging directory is writable by the process itself.

use std::path::{Path, PathBuf};

use contracts::manifest::{DrainMode, HotSwap, ModuleManifest};

use super::jcs;
use super::signature::{self, SignatureError, TrustedKeys};

/// Where one staged application package lives: `data/modules/<id>/<sha>/` (`02 §5`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage {
    /// The module this stage belongs to.
    pub module: String,
    /// SHA-256 of the application package (lower-case hex).
    pub package_sha256: String,
    /// The absolute directory.
    pub directory: PathBuf,
}

impl Stage {
    /// The stage for `module` at `package_sha256` under `modules_root`.
    ///
    /// Both parts are validated: a module id must be the same shape
    /// [`contracts::manifest`] allows (it becomes a directory name), and the hash must
    /// be 64 lower-case hex characters. A caller that passes `../..` must get an error,
    /// not a path outside the root — this is the same containment rule `mt-fs` applies,
    /// enforced here because a `Stage` is built from an application package's manifest
    /// before any file inside it has been trusted.
    ///
    /// # Errors
    ///
    /// [`ValidationFailure::UnsafeStage`] for an unusable id or hash.
    pub fn new(
        modules_root: &Path,
        module: &str,
        package_sha256: &str,
    ) -> Result<Self, ValidationFailure> {
        if !is_safe_component(module) {
            return Err(ValidationFailure::UnsafeStage {
                detail: format!("模块 id {module:?} 不能用作目录名"),
            });
        }
        if !is_lower_hex_sha256(package_sha256) {
            return Err(ValidationFailure::UnsafeStage {
                detail: format!("应用包哈希 {package_sha256:?} 不是 64 位小写十六进制"),
            });
        }
        Ok(Self {
            module: module.to_string(),
            package_sha256: package_sha256.to_string(),
            directory: modules_root.join(module).join(package_sha256),
        })
    }

    /// The `module.json` inside the stage.
    #[must_use]
    pub fn manifest_path(&self) -> PathBuf {
        self.directory.join("module.json")
    }

    /// The executable a manifest's `entry` names, resolved inside the stage.
    ///
    /// # Errors
    ///
    /// [`ValidationFailure::UnsafeEntry`] when `entry` is not a plain relative path, and
    /// [`ValidationFailure::MissingEntry`] when the file is not there. `03 §2` makes
    /// `entry` relative to the module directory, so an absolute one is a packaging
    /// error; resolving it against the stage is what keeps step 3's `program` inside the
    /// directory the signature covered.
    pub fn entry_path(&self, manifest: &ModuleManifest) -> Result<PathBuf, ValidationFailure> {
        let relative = Path::new(&manifest.entry);
        if relative.is_absolute()
            || relative
                .components()
                .any(|component| !matches!(component, std::path::Component::Normal(_)))
        {
            return Err(ValidationFailure::UnsafeEntry {
                detail: format!("entry {:?} 不是安全的相对路径", manifest.entry),
            });
        }
        let path = self.directory.join(relative);
        if !path.is_file() {
            return Err(ValidationFailure::MissingEntry {
                detail: format!("{} 不存在", path.display()),
            });
        }
        Ok(path)
    }
}

/// A manifest that passed all six checks of `04 §2` step 2.
#[derive(Debug, Clone)]
pub struct Validated {
    /// The parsed, validated manifest.
    pub manifest: ModuleManifest,
    /// Which trusted key signed it.
    pub key_id: String,
    /// The stage it was read from.
    pub stage: Stage,
    /// How many `files[]` entries were hashed (0 when the manifest lists none, which a
    /// development build may).
    pub files_hashed: usize,
}

/// Why step 2 refused a stage.
///
/// Each variant is one row of `04 §2`'s "第 2 步：校验失败 → 拒绝激活；更新状态显示失败原因
/// （中文）；删除暂存目录". [`ValidationFailure::message`] is the Chinese sentence the
/// update status shows, so an operator gets "签名校验失败…" rather than "error 7".
#[derive(Debug)]
pub enum ValidationFailure {
    /// The staged directory or its `module.json` is unusable.
    Stage(String),
    /// The stage path itself is unsafe (module id or hash).
    UnsafeStage {
        /// What was wrong.
        detail: String,
    },
    /// `manifest.entry` is not a safe relative path.
    UnsafeEntry {
        /// What was wrong.
        detail: String,
    },
    /// `manifest.entry` names a file that is not there.
    MissingEntry {
        /// What was wrong.
        detail: String,
    },
    /// Check 1: the signature.
    Signature(SignatureError),
    /// Check 2: a file's SHA-256 does not match `files[]`.
    FileHash {
        /// The file, relative to the stage.
        path: String,
        /// The hash the manifest claims.
        expected: String,
        /// The hash actually observed.
        actual: String,
    },
    /// Check 2: a file the manifest lists is not in the package.
    MissingFile {
        /// The file, relative to the stage.
        path: String,
    },
    /// Check 3: `ModuleManifest::validate` refused the document.
    Manifest(String),
    /// Check 4: `protocol.contracts` / `protocol.sdk`.
    Protocol {
        /// The detail, from `ManifestError`.
        detail: String,
    },
    /// Check 5: `routes` differ from `contracts/routes.yaml`.
    Routes {
        /// Human-readable list of the differences.
        detail: String,
    },
    /// Check 6: `state_version` changed, which `04 §2` says is a stop-the-world swap.
    StateVersion {
        /// The running generation's value.
        current: u32,
        /// The staged manifest's value.
        staged: u32,
    },
    /// The module's own `hot_swap` (or its id) forbids a swap.
    NotSwappable {
        /// The Chinese reason.
        detail: String,
    },
    /// A new database migration the package needs (`admin.migrate` gained a step).
    RequiresMigration {
        /// The Chinese reason.
        detail: String,
    },
    /// The runtime environment changed (ffmpeg / system packages / fonts).
    EnvironmentChanged {
        /// What changed.
        detail: String,
    },
    /// The module was marked a bad version by a previous crashloop (`04 §2` row 3).
    BadVersion {
        /// The version, and when it was marked.
        detail: String,
    },
}

impl ValidationFailure {
    /// The Chinese sentence `04 §2` requires the update status to show.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            ValidationFailure::Stage(detail) => format!("暂存目录不可用：{detail}"),
            ValidationFailure::UnsafeStage { detail } => format!("暂存路径不安全：{detail}"),
            ValidationFailure::UnsafeEntry { detail } => format!("清单的 entry 不安全：{detail}"),
            ValidationFailure::MissingEntry { detail } => format!("清单的 entry 不存在：{detail}"),
            ValidationFailure::Signature(error) => format!("签名校验失败：{error}"),
            ValidationFailure::FileHash {
                path,
                expected,
                actual,
            } => format!("文件校验失败：{path} 的 sha256 是 {actual}，清单声明 {expected}"),
            ValidationFailure::MissingFile { path } => {
                format!("文件校验失败：清单声明的 {path} 不在包里")
            }
            ValidationFailure::Manifest(detail) => format!("清单格式不合法：{detail}"),
            ValidationFailure::Protocol { detail } => format!("协议不兼容：{detail}"),
            ValidationFailure::Routes { detail } => format!("路由与契约不一致：{detail}"),
            ValidationFailure::StateVersion { current, staged } => {
                format!("state_version 从 {current} 变为 {staged}，只能停服切换")
            }
            ValidationFailure::NotSwappable { detail } => format!("不能热替换：{detail}"),
            ValidationFailure::RequiresMigration { detail } => {
                format!("新版本需要执行数据库迁移：{detail}")
            }
            ValidationFailure::EnvironmentChanged { detail } => {
                format!("运行环境发生变化：{detail}")
            }
            ValidationFailure::BadVersion { detail } => {
                format!("此版本已被标记为坏版本：{detail}")
            }
        }
    }
}

impl std::fmt::Display for ValidationFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for ValidationFailure {}

/// What step 2 compares against: the generation currently serving the module.
///
/// `None` when there is nothing to replace (a first activation), in which case checks 5
/// and 6 still run but there is no "same as before" to compare with.
#[derive(Debug, Clone, Default)]
pub struct Running {
    /// The manifest of the generation being replaced.
    pub manifest: Option<ModuleManifest>,
}

impl Running {
    /// Nothing is running: the first activation of a module.
    #[must_use]
    pub fn nothing() -> Self {
        Self::default()
    }

    /// The generation whose manifest is `manifest`.
    #[must_use]
    pub fn manifest(manifest: ModuleManifest) -> Self {
        Self {
            manifest: Some(manifest),
        }
    }
}

/// Everything step 2 needs besides the directory.
#[derive(Debug, Clone, Default)]
pub struct Policy {
    /// The trusted keys. Empty refuses every signed manifest, which is the safe
    /// default for an image built without `keys/`.
    pub keys: TrustedKeys,
    /// Whether this build's own `admin.migrate` gained a step since the package was
    /// produced. The updater computes it from the package's `manifest.json` (`04 §5`);
    /// the host only needs the answer.
    pub requires_migration: bool,
    /// Why a migration is needed, for the Chinese refusal text.
    pub migration_detail: String,
    /// A runtime-environment difference the updater detected (ffmpeg version, system
    /// packages, fonts) — `04 §2`'s fourth "不能热替换" row.
    pub environment_change: Option<String>,
    /// Bad versions: `(module, version)` pairs a previous crashloop marked.
    pub bad_versions: Vec<(String, String)>,
}

impl Policy {
    /// A policy that trusts `keys` and has nothing extra to refuse.
    #[must_use]
    pub fn trusting(keys: TrustedKeys) -> Self {
        Self {
            keys,
            ..Self::default()
        }
    }
}

/// **Step 2.** Runs the six checks of `04 §2` against `stage`.
///
/// # Errors
///
/// [`ValidationFailure`] naming the first check that failed. The caller
/// ([`super::engine`]) reports `message()` in the update status and deletes the staging
/// directory — which is the whole of `04 §2`'s first refusal row.
pub fn validate(
    stage: &Stage,
    running: &Running,
    policy: &Policy,
) -> Result<Validated, ValidationFailure> {
    // The document is read once, as text: the signature covers the *text*'s canonical
    // form, so re-serialising `ModuleManifest` first would sign different bytes.
    let document = std::fs::read_to_string(stage.manifest_path()).map_err(|error| {
        ValidationFailure::Stage(format!("{}: {error}", stage.manifest_path().display()))
    })?;
    let raw: serde_json::Value = serde_json::from_str(&document)
        .map_err(|error| ValidationFailure::Manifest(error.to_string()))?;

    // A bad version is refused before anything expensive runs, and it is the one
    // refusal that is not about *this* document's contents.
    if let Some(version) = raw.get("version").and_then(serde_json::Value::as_str) {
        if let Some((_, detail)) = policy
            .bad_versions
            .iter()
            .find(|(module, marked)| module == &stage.module && marked == version)
        {
            return Err(ValidationFailure::BadVersion {
                detail: format!("{version} 曾在 {detail} 之后进入 crashloop，不再自动尝试"),
            });
        }
    }

    // 1. Signature, over the canonical document with `signature` removed.
    let signature = raw
        .get("signature")
        .cloned()
        .map(serde_json::from_value::<contracts::manifest::Signature>)
        .transpose()
        .map_err(|error| ValidationFailure::Manifest(format!("signature: {error}")))?;
    let verified = signature::verify(&document, signature.as_ref(), &policy.keys)
        .map_err(ValidationFailure::Signature)?;

    // 2. `files[].sha256`.
    let files = parse_file_entries(&raw)?;
    let files_hashed = verify_files(stage, &files)?;

    // 3. Schema and every §2 rule.
    let manifest: ModuleManifest = serde_json::from_value(raw.clone())
        .map_err(|error| ValidationFailure::Manifest(error.to_string()))?;
    manifest
        .validate()
        .map_err(|error| ValidationFailure::Manifest(error.to_string()))?;

    // 4. `protocol.contracts` / `protocol.sdk`. `validate()` already re-derives both, so
    //    reaching here means they are compatible; the explicit call keeps the check
    //    visible in the order `04 §2` lists it and would catch a future `validate()`
    //    that stopped covering one of them.
    if !manifest.protocol.contracts_match() {
        return Err(ValidationFailure::Protocol {
            detail: format!("protocol.contracts = {:?}", manifest.protocol.contracts),
        });
    }
    if !manifest.protocol.sdk_matches() {
        return Err(ValidationFailure::Protocol {
            detail: format!("protocol.sdk = {:?}", manifest.protocol.sdk),
        });
    }

    // 5. `routes` == `contracts/routes.yaml` for this owner (`03 §1`).
    check_routes(&manifest)?;

    // 6. `state_version` equality.
    if let Some(current) = &running.manifest {
        if current.state_version != manifest.state_version {
            return Err(ValidationFailure::StateVersion {
                current: current.state_version,
                staged: manifest.state_version,
            });
        }
        // The three "不能热替换" rows that are not about `state_version`.
        if current.hot_swap == HotSwap::RestartOnly || manifest.hot_swap == HotSwap::RestartOnly {
            return Err(ValidationFailure::NotSwappable {
                detail: format!(
                    "{} 的 hot_swap 是 restart-only（host / storaged / gateway 只能停服切换，\
                     执行任务期间的 backup / updater 也是）",
                    manifest.id
                ),
            });
        }
        if !current.can_hot_swap_to(&manifest) {
            return Err(ValidationFailure::NotSwappable {
                detail: format!(
                    "{} 的新代次不再提供 {} 中的全部能力",
                    manifest.id,
                    current.provides.join(", ")
                ),
            });
        }
    } else if manifest.hot_swap == HotSwap::RestartOnly {
        return Err(ValidationFailure::NotSwappable {
            detail: format!("{} 的 hot_swap 是 restart-only", manifest.id),
        });
    }
    if policy.requires_migration {
        return Err(ValidationFailure::RequiresMigration {
            detail: if policy.migration_detail.is_empty() {
                "应用包的 manifest.json 声明了新的数据库迁移".to_string()
            } else {
                policy.migration_detail.clone()
            },
        });
    }
    if let Some(change) = &policy.environment_change {
        return Err(ValidationFailure::EnvironmentChanged {
            detail: change.clone(),
        });
    }

    // Step 3 needs the executable, so its absence is a step-2 refusal rather than a
    // confusing `spawn` failure later.
    stage.entry_path(&manifest)?;

    Ok(Validated {
        manifest,
        key_id: verified.key_id,
        stage: stage.clone(),
        files_hashed,
    })
}

/// One `files[]` entry, parsed loosely.
///
/// Parsed before the typed manifest because check 2 must run on the *document*, and a
/// document whose `files` are malformed should be refused by check 3 with a message
/// about `files` rather than by check 2 with a message about hashing.
fn parse_file_entries(
    raw: &serde_json::Value,
) -> Result<Vec<contracts::manifest::FileEntry>, ValidationFailure> {
    let Some(entries) = raw.get("files").and_then(serde_json::Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut parsed = Vec::with_capacity(entries.len());
    for entry in entries {
        parsed.push(
            serde_json::from_value::<contracts::manifest::FileEntry>(entry.clone())
                .map_err(|error| ValidationFailure::Manifest(format!("files[]: {error}")))?,
        );
    }
    Ok(parsed)
}

/// **Check 2.** Hashes every `files[]` entry inside the stage.
///
/// Returns how many files were hashed. A manifest with an empty `files` list hashes
/// nothing: `03 §2` allows that for a development build, and the signature is what
/// still makes it trustworthy in the sense that matters — *who* wrote it.
fn verify_files(
    stage: &Stage,
    files: &[contracts::manifest::FileEntry],
) -> Result<usize, ValidationFailure> {
    use sha2::Digest as _;
    let mut hashed = 0;
    for file in files {
        let relative = Path::new(&file.path);
        if relative.is_absolute()
            || relative
                .components()
                .any(|component| !matches!(component, std::path::Component::Normal(_)))
        {
            return Err(ValidationFailure::UnsafeEntry {
                detail: format!("files[].path {:?} 不是安全的相对路径", file.path),
            });
        }
        let path = stage.directory.join(relative);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(_) => {
                return Err(ValidationFailure::MissingFile {
                    path: file.path.clone(),
                })
            }
        };
        let digest = sha2::Sha256::digest(&bytes);
        let actual = mt_auth::bytes_to_hex(&digest);
        if actual != file.sha256 {
            return Err(ValidationFailure::FileHash {
                path: file.path.clone(),
                expected: file.sha256.clone(),
                actual,
            });
        }
        hashed += 1;
    }
    Ok(hashed)
}

/// **Check 5.** `routes` must equal `contracts/routes.yaml`'s rows for this owner.
///
/// `03 §1`: "host 启动模块时，校验模块清单里的 `routes` 与 `routes.yaml` 中该 owner 的
/// 路由**完全一致**，不一致就拒绝激活。这一条保证模块无法私自新增路由，也无法私自把路由
/// 改成公开。"
///
/// "完全一致" compares the five fields a row carries: `method`, `path`, `auth`,
/// `timeout_ms` and `stream`. The `id` is compared too — two modules could otherwise
/// both claim `GET /api/folders` with different ids and the gateway's diagnostic would
/// name the wrong row.
///
/// The **set** is compared in both directions, so a missing row is as loud as an extra
/// one: a module that dropped a route would leave the gateway forwarding to a socket that
/// does not answer.
fn check_routes(manifest: &ModuleManifest) -> Result<(), ValidationFailure> {
    let contract = contracts::routes::by_owner(&manifest.id);
    let mut differences: Vec<String> = Vec::new();

    for route in &manifest.routes {
        let matches = contract.iter().any(|row| {
            row.id == route.id
                && row.method.eq_ignore_ascii_case(&route.method)
                && row.path == route.path
                && row.auth.as_str() == route.auth
                && row.timeout_ms == route.timeout_ms
                && row.stream == route.stream
        });
        if !matches {
            differences.push(format!(
                "清单声明了契约中不存在的路由 {} {} {}（契约里 {} 有 {} 行）",
                route.method,
                route.path,
                route.id,
                manifest.id,
                contract.len()
            ));
        }
    }

    for row in &contract {
        let declared = manifest.routes.iter().any(|route| {
            route.id == row.id
                && route.method.eq_ignore_ascii_case(row.method)
                && route.path == row.path
                && row.auth.as_str() == route.auth
                && route.timeout_ms == row.timeout_ms
                && route.stream == row.stream
        });
        if !declared {
            differences.push(format!(
                "契约中的路由 {} {} {} 没有出现在清单里",
                row.method, row.path, row.id
            ));
        }
    }

    if differences.is_empty() {
        return Ok(());
    }
    let shown: Vec<String> = differences.iter().take(5).cloned().collect();
    let more = if differences.len() > shown.len() {
        format!("（还有 {} 处差异）", differences.len() - shown.len())
    } else {
        String::new()
    };
    Err(ValidationFailure::Routes {
        detail: format!("{}{more}", shown.join("；")),
    })
}

/// `04 §2`'s fourth "不能热替换" row, as a function: did the runtime environment change?
///
/// The updater computes the two sides; the host only needs the decision. Kept as a
/// named function rather than an inline `if` so the refusal is testable and so the
/// reason string is written once.
#[must_use]
pub fn environment_change(
    current: &RuntimeEnvironment,
    staged: &RuntimeEnvironment,
) -> Option<String> {
    let mut changes: Vec<String> = Vec::new();
    if current.ffmpeg != staged.ffmpeg {
        changes.push(format!(
            "ffmpeg 版本 {} → {}",
            display_or_unknown(&current.ffmpeg),
            display_or_unknown(&staged.ffmpeg)
        ));
    }
    if current.system_packages_hash != staged.system_packages_hash {
        changes.push("系统包发生变化".to_string());
    }
    if current.fonts_hash != staged.fonts_hash {
        changes.push("字体发生变化".to_string());
    }
    if changes.is_empty() {
        None
    } else {
        Some(changes.join("；"))
    }
}

/// The part of the runtime environment that makes a swap a full-image update
/// (`04 §2`, `04 §5` row C).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuntimeEnvironment {
    /// `ffmpeg -version`'s first line, verbatim.
    pub ffmpeg: String,
    /// Some stable digest of the image's package list.
    pub system_packages_hash: String,
    /// Some stable digest of the image's `/usr/share/fonts`.
    pub fonts_hash: String,
}

fn display_or_unknown(value: &str) -> &str {
    if value.is_empty() {
        "（未知）"
    } else {
        value
    }
}

/// Is `text` usable as one path component?
fn is_safe_component(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 64
        && text != "."
        && text != ".."
        && text.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_'
        })
}

/// 64 lower-case hex characters (`03 §2`'s `files[].sha256` rule, reused for the stage).
fn is_lower_hex_sha256(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Which drain mode a [`Validated`] manifest asks for, re-exported so the engine does
/// not reach through the manifest for every step.
#[must_use]
pub fn drain_mode(manifest: &ModuleManifest) -> DrainMode {
    manifest.drain.mode
}

/// The canonical form of a manifest, for a log line after a successful activation.
///
/// # Errors
///
/// [`jcs::CanonicalError`] when the document has no canonical form.
pub fn canonical_manifest(document: &str) -> Result<String, jcs::CanonicalError> {
    jcs::canonicalise_without(document, "signature")
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::manifest::{
        Drain, Health, ModuleRoute, Permissions, Platform, Protocol, Resources, StorageSpec,
    };

    fn manifest(id: &str, routes: Vec<ModuleRoute>) -> ModuleManifest {
        ModuleManifest {
            schema: contracts::manifest::MANIFEST_SCHEMA,
            id: id.to_string(),
            kind: contracts::manifest::ModuleKind::NativeModule,
            version: "1.2.00".to_string(),
            platform: vec![Platform::new("linux-amd64")],
            entry: "bin/mod-test".to_string(),
            protocol: Protocol::default(),
            provides: Vec::new(),
            requires: Vec::new(),
            routes,
            events: Default::default(),
            storage: StorageSpec::default(),
            permissions: Permissions::default(),
            config_keys: Vec::new(),
            state_version: 1,
            resources: Resources { rss_soft_mb: 128 },
            health: Health {
                ready_timeout_ms: 10_000,
            },
            drain: Drain {
                mode: DrainMode::Requests,
                timeout_ms: 30_000,
            },
            hot_swap: HotSwap::Allowed,
            files: Vec::new(),
            signature: None,
        }
    }

    fn contract_route(id: &str) -> ModuleRoute {
        let row = contracts::routes::by_id(id).expect("the contract has that row");
        ModuleRoute {
            id: row.id.to_string(),
            method: row.method.to_string(),
            path: row.path.to_string(),
            auth: row.auth.as_str().to_string(),
            timeout_ms: row.timeout_ms,
            stream: row.stream,
        }
    }

    #[test]
    fn a_stage_path_cannot_escape_the_modules_root() {
        let root = Path::new("/srv/data/modules");
        let good = Stage::new(root, "catalog", &"a".repeat(64)).expect("good");
        assert_eq!(
            good.directory,
            Path::new("/srv/data/modules/catalog").join("a".repeat(64))
        );
        for (module, sha) in [
            ("../evil", "a".repeat(64)),
            ("Catalog", "a".repeat(64)),
            ("catalog", "A".repeat(64)),
            ("catalog", "abc".to_string()),
            ("", "a".repeat(64)),
        ] {
            assert!(
                Stage::new(root, module, &sha).is_err(),
                "{module:?} / {sha:?} must be refused"
            );
        }
    }

    /// Check 5 accepts a manifest whose routes are exactly the contract's.
    #[test]
    fn routes_matching_the_contract_are_accepted() {
        let routes: Vec<ModuleRoute> = contracts::routes::by_owner("catalog")
            .iter()
            .map(|row| ModuleRoute {
                id: row.id.to_string(),
                method: row.method.to_string(),
                path: row.path.to_string(),
                auth: row.auth.as_str().to_string(),
                timeout_ms: row.timeout_ms,
                stream: row.stream,
            })
            .collect();
        let declared = manifest("catalog", routes);
        check_routes(&declared).expect("exact match");
    }

    #[test]
    fn an_extra_route_is_refused() {
        let mut declared = manifest(
            "catalog",
            contracts::routes::by_owner("catalog")
                .iter()
                .map(|row| ModuleRoute {
                    id: row.id.to_string(),
                    method: row.method.to_string(),
                    path: row.path.to_string(),
                    auth: row.auth.as_str().to_string(),
                    timeout_ms: row.timeout_ms,
                    stream: row.stream,
                })
                .collect(),
        );
        declared.routes.push(ModuleRoute {
            id: "catalog.private".to_string(),
            method: "GET".to_string(),
            path: "/api/private-secret".to_string(),
            auth: "public".to_string(),
            timeout_ms: 1000,
            stream: false,
        });
        let error = check_routes(&declared).expect_err("an extra route is refused");
        assert!(matches!(error, ValidationFailure::Routes { .. }));
        assert!(error.message().contains("路由与契约不一致"), "{error}");
        assert!(error.message().contains("/api/private-secret"), "{error}");
    }

    #[test]
    fn a_missing_route_is_refused() {
        let mut routes: Vec<ModuleRoute> = contracts::routes::by_owner("catalog")
            .iter()
            .map(|row| ModuleRoute {
                id: row.id.to_string(),
                method: row.method.to_string(),
                path: row.path.to_string(),
                auth: row.auth.as_str().to_string(),
                timeout_ms: row.timeout_ms,
                stream: row.stream,
            })
            .collect();
        routes.pop();
        let error = check_routes(&manifest("catalog", routes)).expect_err("a dropped route");
        assert!(matches!(error, ValidationFailure::Routes { .. }));
    }

    /// Changing `auth` is the attack `03 §1` names: a module making its own route public.
    #[test]
    fn changing_a_route_to_public_is_refused() {
        let mut routes: Vec<ModuleRoute> = contracts::routes::by_owner("catalog")
            .iter()
            .map(|row| ModuleRoute {
                id: row.id.to_string(),
                method: row.method.to_string(),
                path: row.path.to_string(),
                auth: row.auth.as_str().to_string(),
                timeout_ms: row.timeout_ms,
                stream: row.stream,
            })
            .collect();
        routes[0].auth = "public".to_string();
        let error = check_routes(&manifest("catalog", routes)).expect_err("public is refused");
        assert!(matches!(error, ValidationFailure::Routes { .. }));
    }

    /// A timeout change is a contract change, so it is refused too: `02 §7` fixes the
    /// numbers and the gateway enforces them from `routes.yaml`, not from a manifest.
    #[test]
    fn changing_a_timeout_is_refused() {
        let mut routes: Vec<ModuleRoute> = contracts::routes::by_owner("catalog")
            .iter()
            .map(|row| ModuleRoute {
                id: row.id.to_string(),
                method: row.method.to_string(),
                path: row.path.to_string(),
                auth: row.auth.as_str().to_string(),
                timeout_ms: row.timeout_ms,
                stream: row.stream,
            })
            .collect();
        routes[0].timeout_ms = 1;
        assert!(check_routes(&manifest("catalog", routes)).is_err());
    }

    /// `scan` *does* own contract rows, so an empty `routes` list is refused in the
    /// "missing route" direction. The check is a set comparison in both directions, which
    /// is what `03 §1` means by 完全一致.
    #[test]
    fn a_module_that_owns_rows_must_declare_them() {
        let error = check_routes(&manifest("scan", Vec::new())).expect_err("scan owns rows");
        assert!(matches!(error, ValidationFailure::Routes { .. }));
        assert!(error.message().contains("/api/scan"), "{error}");
    }

    /// A module whose owner has no rows at all (a plugin runner, a watcher) declares none,
    /// and the comparison accepts "both empty" rather than refusing every one of them.
    #[test]
    fn an_owner_with_no_contract_rows_declares_no_routes() {
        let owner = contracts::routes::owners()
            .into_iter()
            .find(|owner| contracts::routes::by_owner(owner).is_empty());
        // Every owner in the contract has rows today, so the "both empty" case is
        // exercised against a made-up id, which is exactly the shape a `watcher` has.
        let _ = owner;
        let mut declared = manifest("watcher", Vec::new());
        declared.kind = contracts::manifest::ModuleKind::NativeModule;
        check_routes(&declared).expect("watcher owns no public rows");
    }

    #[test]
    fn an_environment_change_is_reported_per_field() {
        let base = RuntimeEnvironment {
            ffmpeg: "ffmpeg version 6.1".to_string(),
            system_packages_hash: "aaa".to_string(),
            fonts_hash: "bbb".to_string(),
        };
        assert!(environment_change(&base, &base.clone()).is_none());

        let mut ffmpeg = base.clone();
        ffmpeg.ffmpeg = "ffmpeg version 7.0".to_string();
        let detail = environment_change(&base, &ffmpeg).expect("changed");
        assert!(detail.contains("ffmpeg"), "{detail}");
        assert!(detail.contains("6.1") && detail.contains("7.0"), "{detail}");

        let mut packages = base.clone();
        packages.system_packages_hash = "ccc".to_string();
        assert!(environment_change(&base, &packages)
            .expect("changed")
            .contains("系统包"));

        let mut fonts = base.clone();
        fonts.fonts_hash = "ddd".to_string();
        assert!(environment_change(&base, &fonts)
            .expect("changed")
            .contains("字体"));

        // An unknown value still produces a readable message rather than " → ".
        let mut unknown = base.clone();
        unknown.system_packages_hash = "ccc".to_string();
        unknown.ffmpeg.clear();
        let detail = environment_change(&base, &unknown).expect("changed");
        assert!(detail.contains("（未知）"), "{detail}");
    }

    #[test]
    fn the_refusal_messages_are_chinese_and_name_the_reason() {
        assert!(ValidationFailure::StateVersion {
            current: 1,
            staged: 2
        }
        .message()
        .contains("state_version"));
        assert!(ValidationFailure::RequiresMigration {
            detail: "admin.migrate 新增了 v54".to_string()
        }
        .message()
        .contains("数据库迁移"));
        assert!(ValidationFailure::NotSwappable {
            detail: "gateway 是 restart-only".to_string()
        }
        .message()
        .contains("不能热替换"));
        assert!(ValidationFailure::EnvironmentChanged {
            detail: "ffmpeg 版本变化".to_string()
        }
        .message()
        .contains("运行环境"));
        // The contract route helper is exercised so a contract change fails here too.
        assert_eq!(contract_route("catalog.folders").path, "/api/folders");
    }
}
