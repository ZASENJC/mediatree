//! `ModuleManifest` — the `module.json` contract (03-contracts.md §2).
//!
//! Every module, core service and plugin ships a `module.json` next to its
//! binary. The host reads it before activating anything, so this file is the
//! boundary that decides *what a module is allowed to do*:
//!
//! | field | enforcement |
//! |---|---|
//! | `routes` | must equal the rows `contracts/routes.yaml` assigns to `id`, else the host refuses to activate the module (03 §1) |
//! | `storage.read` | becomes the SQLite authorizer grant ([`StorageSpec`] → `mt_store::ReadGrant`) |
//! | `storage.commands` | command-name prefixes the module may call on storaged |
//! | `permissions.net` | outbound host allowlist enforced by `mt-net` |
//! | `permissions.exec` | external programs enforced by `mt-proc` |
//! | `config_keys` | readable config keys; sensitive keys must be listed explicitly |
//! | `requires` | capability resolution at start-up; a missing *optional* dependency degrades, a missing required one refuses activation |
//! | `state_version` | a mismatch between generations forbids hot swap (04-hot-swap.md) |
//! | `drain.mode` | how the generation is retired |
//! | `hot_swap` | `allowed` or `restart-only` |
//! | `signature` | ed25519 over the JCS-canonical JSON with `signature` removed |
//!
//! # Validation lives here, not in the host
//!
//! [`ModuleManifest::validate`] encodes every rule §2 states in prose (capability
//! syntax, `name@major` format, `["*"]` column grants, the frozen `hot_swap`
//! restrictions, path containment). Putting it in the contract crate means the
//! packaging tool (`cargo xtask bundle`, G3) and the host reject the same
//! manifests for the same reasons, and `contracts/manifest.schema.json` is
//! derived from these very types so the two can't disagree.

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};

/// The manifest schema version this crate implements.
///
/// `schema` is the *document* version (this file's shape). It is not the app
/// version and not `contract_version`; a breaking manifest change bumps it and
/// the host refuses unknown values.
pub const MANIFEST_SCHEMA: u32 = 1;

/// `03-contracts.md` §2: `protocol.contracts` must fall inside this range for a
/// module to load against this build.
pub const CONTRACT_RANGE: &str = ">=1.0.0, <2.0.0";

/// `03-contracts.md` §2: the SDK generation a module was built against.
pub const SDK_GENERATION: &str = "1";

/// What kind of artifact this manifest describes (`03 §2`, `kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ModuleKind {
    /// A Rust process under `modules/<id>/` that serves public HTTP routes.
    NativeModule,
    /// A core service: `mt-host`, `mt-gateway`, `mt-storaged`, `plugin-runner`.
    CoreService,
    /// A Wasm component under `plugins/<name>/`.
    WasmPlugin,
    /// A frontend ESM package loaded by the app shell (`03 §9.1`).
    FrontendFeature,
    /// A frontend extension (`extension-ass`, `extension-vr`; `03 §9`).
    FrontendExtension,
}

impl ModuleKind {
    /// Whether this kind serves public HTTP routes.
    ///
    /// Only native modules and core services own rows in `routes.yaml`;
    /// `cargo xtask check-routes` enforces that (`check_one_manifest` rejects any
    /// other kind that declares routes).
    #[must_use]
    pub fn owns_routes(self) -> bool {
        // "May own", not "must own": gateway and host are core services with
        // public rows, while storaged and plugin-runner are internal-only
        // (02 §2.1). See `requires_routes` for the mandatory case.
        matches!(self, ModuleKind::NativeModule | ModuleKind::CoreService)
    }

    /// Whether this kind **must** declare at least one route (CCR-005).
    ///
    /// A `native-module` is a public route owner by definition. A
    /// `core-service` may own rows (gateway, host) or none at all (storaged,
    /// plugin-runner, whose interface is internal UDS), so it is not required.
    #[must_use]
    pub fn requires_routes(self) -> bool {
        matches!(self, ModuleKind::NativeModule)
    }

    /// The manifest's `kind` spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            ModuleKind::NativeModule => "native-module",
            ModuleKind::CoreService => "core-service",
            ModuleKind::WasmPlugin => "wasm-plugin",
            ModuleKind::FrontendFeature => "frontend-feature",
            ModuleKind::FrontendExtension => "frontend-extension",
        }
    }
}

/// A platform identifier (`03 §2`, `platform`), e.g. `linux-amd64`.
///
/// Kept as a string newtype rather than an enum: the value set grows with each
/// release target (`rust/deny.toml` lists four today) and a closed enum in the
/// contract crate would turn adding a target into a contract change.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Platform(String);

impl Platform {
    /// Builds a platform id from its wire spelling.
    #[must_use]
    pub fn new(text: impl Into<String>) -> Self {
        Platform(text.into())
    }

    /// The wire spelling.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether this id names a Linux amd64 target.
    #[must_use]
    pub fn is_linux_amd64(&self) -> bool {
        self.0 == "linux-amd64"
    }

    /// Whether this id names a Linux arm64 target.
    #[must_use]
    pub fn is_linux_arm64(&self) -> bool {
        self.0 == "linux-arm64"
    }

    /// Whether the id is one of the four targets the release images build.
    #[must_use]
    pub fn is_known(&self) -> bool {
        matches!(
            self.0.as_str(),
            "linux-amd64" | "linux-arm64" | "darwin-amd64" | "darwin-arm64"
        )
    }
}

impl fmt::Display for Platform {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// The `protocol` object (`03 §2`).
///
/// `contracts` is a semver *range* the module accepts, checked against
/// [`CONTRACT_RANGE`] when the host loads it. `ipc` names the transport
/// (`http1-uds@1` today, 03 §3.2) and `sdk` the SDK generation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Protocol {
    /// IPC transport, e.g. `http1-uds@1`.
    pub ipc: String,
    /// Semver range this module accepts, e.g. `>=1.0.0, <2.0.0`.
    pub contracts: String,
    /// SDK generation, `"1"`.
    pub sdk: String,
}

impl Default for Protocol {
    fn default() -> Self {
        Self {
            ipc: "http1-uds@1".to_string(),
            contracts: CONTRACT_RANGE.to_string(),
            sdk: SDK_GENERATION.to_string(),
        }
    }
}

impl Protocol {
    /// Whether the transport is the one 03 §3.2 specifies.
    #[must_use]
    pub fn uses_uds(&self) -> bool {
        self.ipc == "http1-uds@1"
    }

    /// Whether the SDK generation matches this build.
    #[must_use]
    pub fn sdk_matches(&self) -> bool {
        self.sdk == SDK_GENERATION
    }

    /// Whether the declared contract range is the one this build requires.
    ///
    /// A production parser for arbitrary semver ranges is deliberately not here:
    /// `03 §2` fixes the range for the whole rewrite, so the honest check is
    /// equality, and a module that needs a different range has to change the
    /// contract (and `CONTRACT_RANGE`) through a CCR.
    #[must_use]
    pub fn contracts_match(&self) -> bool {
        self.contracts == CONTRACT_RANGE
    }
}

/// One entry of `requires` (`03 §2`).
///
/// `cap` is a capability string in `name@major` form; `optional: true` means the
/// module still starts (degraded) when nobody provides it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequiredCapability {
    /// Capability string, e.g. `storage.write@1`.
    pub cap: String,
    /// Absent when required, `true` when missing is survivable.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub optional: bool,
}

impl RequiredCapability {
    /// A mandatory capability.
    #[must_use]
    pub fn required(cap: impl Into<String>) -> Self {
        Self {
            cap: cap.into(),
            optional: false,
        }
    }

    /// An optional capability.
    #[must_use]
    pub fn optional(cap: impl Into<String>) -> Self {
        Self {
            cap: cap.into(),
            optional: true,
        }
    }

    /// The capability name without its `@major` suffix.
    #[must_use]
    pub fn name(&self) -> &str {
        self.cap
            .split_once('@')
            .map_or(self.cap.as_str(), |(name, _)| name)
    }

    /// The major version, when the string is well formed.
    #[must_use]
    pub fn major(&self) -> Option<u32> {
        self.cap
            .split_once('@')
            .and_then(|(_, major)| major.parse().ok())
    }
}

/// A capability string in `name@major` form (`03 §2`).
///
/// Accepts `[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*)*@<digits>`; the rules are
/// stated in §2 ("`name@major`", host matches on major only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capability<'a> {
    /// The dotted name, e.g. `storage.write`.
    pub name: &'a str,
    /// The major version.
    pub major: u32,
}

impl<'a> Capability<'a> {
    /// Parses `name@major`, returning `None` for anything malformed.
    #[must_use]
    pub fn parse(text: &'a str) -> Option<Self> {
        let (name, major) = text.rsplit_once('@')?;
        if name.is_empty() || major.is_empty() {
            return None;
        }
        if !major.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        if !name.split('.').all(is_ident_segment) {
            return None;
        }
        Some(Capability {
            name,
            major: major.parse().ok()?,
        })
    }
}

/// `[a-z][a-z0-9_]*` — one dotted segment of a capability name.
fn is_ident_segment(segment: &str) -> bool {
    let mut bytes = segment.bytes();
    match bytes.next() {
        Some(first) if first.is_ascii_lowercase() => {}
        _ => return false,
    }
    bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

/// `routes[]` of a manifest (`03 §2`).
///
/// This is a *declaration*, not a definition: 03 §1 requires it to equal the
/// rows `routes.yaml` assigns to the module, so a module can neither add a route
/// nor promote one to `public`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModuleRoute {
    /// Contract route id, e.g. `folders.list`.
    pub id: String,
    /// HTTP method, upper-case.
    pub method: String,
    /// axum-syntax path.
    pub path: String,
    /// `public` | `app` | `media` | `download`.
    pub auth: String,
    /// Per-route gateway timeout; `0` = unlimited.
    pub timeout_ms: u32,
    /// `true` for byte-stream responses.
    pub stream: bool,
}

/// `events` of a manifest (`03 §2`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventSubscriptions {
    /// Event types this module publishes.
    #[serde(default)]
    pub publish: Vec<String>,
    /// Event types this module subscribes to.
    #[serde(default)]
    pub subscribe: Vec<String>,
}

impl EventSubscriptions {
    /// Whether the module neither publishes nor subscribes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.publish.is_empty() && self.subscribe.is_empty()
    }
}

/// `storage` of a manifest (`03 §2`, `03 §4.3`).
///
/// `read` becomes the authorizer grant: a table missing from the map is denied
/// outright, and `["*"]` grants every column *including ones a future migration
/// adds* (`mt_store::ReadGrant`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageSpec {
    /// Table name → allowed columns, in declaration order.
    #[serde(default)]
    pub read: TableGrantMap,
    /// Allowed storaged command-name prefixes, e.g. `["catalog.*"]`.
    #[serde(default)]
    pub commands: Vec<String>,
}

/// The map type used for `storage.read`.
///
/// A `Vec<(String, Vec<String>)>` would lose the ability to look up a table
/// without scanning, and `BTreeMap` would sort the keys and make the manifest's
/// canonical JSON differ from the hand-written `module.json`. serde_json's
/// `Map` is insertion-ordered (the crate enables `preserve_order`), so a
/// `Vec`-backed newtype with lookup helpers is the smallest faithful choice.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TableGrantMap(Vec<(String, Vec<String>)>);

impl TableGrantMap {
    /// Builds a grant map from `(table, columns)` pairs, preserving order.
    #[must_use]
    pub fn new(pairs: impl IntoIterator<Item = (String, Vec<String>)>) -> Self {
        Self(pairs.into_iter().collect())
    }

    /// The allowed columns for `table`, or `None` when the table is not granted.
    #[must_use]
    pub fn columns(&self, table: &str) -> Option<&[String]> {
        self.0
            .iter()
            .find(|(name, _)| name == table)
            .map(|(_, columns)| columns.as_slice())
    }

    /// Whether `table` is granted at all.
    #[must_use]
    pub fn grants_table(&self, table: &str) -> bool {
        self.columns(table).is_some()
    }

    /// Number of granted tables.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether no table is granted.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Iterates the `(table, columns)` pairs in declaration order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &[String])> {
        self.0
            .iter()
            .map(|(name, cols)| (name.as_str(), cols.as_slice()))
    }
}

impl Serialize for TableGrantMap {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        // A JSON object, not an array of pairs: `storage.read` is written as
        // `{"movies": ["*"], …}` in every manifest and the schema says so.
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (table, columns) in &self.0 {
            map.serialize_entry(table, columns)?;
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for TableGrantMap {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct GrantVisitor;

        impl<'de> serde::de::Visitor<'de> for GrantVisitor {
            type Value = TableGrantMap;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("an object mapping table names to column lists")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut access: A,
            ) -> Result<Self::Value, A::Error> {
                let mut pairs = Vec::with_capacity(access.size_hint().unwrap_or(0));
                while let Some((table, columns)) = access.next_entry::<String, Vec<String>>()? {
                    pairs.push((table, columns));
                }
                Ok(TableGrantMap(pairs))
            }
        }

        deserializer.deserialize_map(GrantVisitor)
    }
}

/// `permissions` of a manifest (`03 §2`).
///
/// Native modules are *not* sandboxed at the OS level (they are signed and come
/// from the trusted release source); `fs` is for audit, while `net` and `exec`
/// are enforced by `mt-net` and `mt-proc`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Permissions {
    /// Filesystem roots the module declares it needs.
    #[serde(default)]
    pub fs: Vec<FsPermission>,
    /// Outbound host allowlist.
    #[serde(default)]
    pub net: Vec<String>,
    /// External programs the module may execute.
    #[serde(default)]
    pub exec: Vec<String>,
}

/// One `permissions.fs` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FsPermission {
    /// Root path, possibly containing `$MEDIA_ROOT` / `$DATA_DIR`.
    pub path: String,
    /// `ro` or `rw`.
    pub mode: String,
}

impl FsPermission {
    /// Whether the grant is read-only.
    #[must_use]
    pub fn is_read_only(&self) -> bool {
        self.mode == "ro"
    }
}

/// `resources` of a manifest (`03 §2`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resources {
    /// Soft RSS ceiling in MiB; the host logs and throttles, it does not kill.
    pub rss_soft_mb: u32,
}

impl Default for Resources {
    fn default() -> Self {
        Self { rss_soft_mb: 128 }
    }
}

/// `health` of a manifest (`03 §2`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Health {
    /// How long `/internal/ready` may take before the generation is failed.
    pub ready_timeout_ms: u32,
}

impl Default for Health {
    fn default() -> Self {
        Self {
            ready_timeout_ms: 10_000,
        }
    }
}

/// How a generation is retired (`03 §2`, `drain.mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DrainMode {
    /// Wait for in-flight requests to finish; no task handover.
    Requests,
    /// Hand over at a task checkpoint (scan / metadata / backup / updater).
    Tasks,
}

impl DrainMode {
    /// The wire spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            DrainMode::Requests => "requests",
            DrainMode::Tasks => "tasks",
        }
    }
}

/// `drain` of a manifest (`03 §2`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Drain {
    /// How in-flight work is retired.
    pub mode: DrainMode,
    /// How long to wait before a forced stop.
    pub timeout_ms: u32,
}

impl Default for Drain {
    fn default() -> Self {
        Self {
            mode: DrainMode::Requests,
            timeout_ms: 30_000,
        }
    }
}

/// `hot_swap` of a manifest (`03 §2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HotSwap {
    /// Compatible generations may replace each other without a restart.
    Allowed,
    /// Only a full stop/start of the service may replace this module.
    RestartOnly,
}

impl HotSwap {
    /// The wire spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            HotSwap::Allowed => "allowed",
            HotSwap::RestartOnly => "restart-only",
        }
    }
}

/// One `files[]` entry (`03 §2`).
///
/// ADR-009: module versions equal the app-package version, so a file only
/// changes identity through its `sha256`. The hash is what lets the updater
/// replace only the modules that actually changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileEntry {
    /// Path relative to the module directory, e.g. `bin/mod-catalog`.
    pub path: String,
    /// Lower-case hex SHA-256 of the file.
    pub sha256: String,
}

/// `signature` of a manifest (`03 §2`).
///
/// The signature covers the JCS-canonical JSON with this object removed. Public
/// keys ship in the image under `/opt/mediatree/keys/`, never in the app package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Signature {
    /// Signature algorithm; `ed25519` is the only one this build accepts.
    pub alg: String,
    /// Key id, e.g. `mediatree-release-1`.
    pub key_id: String,
    /// Base64 signature.
    pub sig: String,
}

impl Signature {
    /// Whether the algorithm is the one ADR-004/03 §2 requires.
    #[must_use]
    pub fn is_ed25519(&self) -> bool {
        self.alg == "ed25519"
    }
}

/// A config key a module may read (`03 §2`, `config_keys`).
///
/// Newtype instead of a bare `String` so the sensitive-key rule (below) has a
/// place to live.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ConfigKey(String);

impl ConfigKey {
    /// Builds a key from its wire spelling.
    #[must_use]
    pub fn new(text: impl Into<String>) -> Self {
        ConfigKey(text.into())
    }

    /// The wire spelling.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Keys `03 §2` calls sensitive: they must be listed explicitly in
    /// `config_keys`, never granted by a wildcard.
    #[must_use]
    pub fn is_sensitive(&self) -> bool {
        self.0 == "tmdb_access_token" || self.0.starts_with("auth_")
    }
}

/// The whole `module.json` document (`03-contracts.md` §2).
///
/// Field order matches §2's example so the checked-in `module.json` files and the
/// schema read the same way as the specification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModuleManifest {
    /// Document schema version; see [`MANIFEST_SCHEMA`].
    pub schema: u32,
    /// Module id. Equal to the directory name and to `routes.yaml`'s `owner`.
    pub id: String,
    /// Artifact kind.
    pub kind: ModuleKind,
    /// App-package version (ADR-009: modules have no version of their own).
    pub version: String,
    /// Platforms this build is valid on.
    pub platform: Vec<Platform>,
    /// Entry point relative to the module directory.
    pub entry: String,
    /// IPC / contract / SDK generations.
    pub protocol: Protocol,
    /// Capabilities this module provides.
    #[serde(default)]
    pub provides: Vec<String>,
    /// Capabilities this module needs.
    #[serde(default)]
    pub requires: Vec<RequiredCapability>,
    /// Public routes this module serves; must equal `routes.yaml` for `id`.
    #[serde(default)]
    pub routes: Vec<ModuleRoute>,
    /// Event types published and subscribed.
    #[serde(default)]
    pub events: EventSubscriptions,
    /// Storage grants.
    #[serde(default)]
    pub storage: StorageSpec,
    /// Filesystem / network / exec permissions.
    #[serde(default)]
    pub permissions: Permissions,
    /// Readable config keys.
    #[serde(default)]
    pub config_keys: Vec<ConfigKey>,
    /// Format version of this module's own persisted state.
    pub state_version: u32,
    /// Resource hints.
    pub resources: Resources,
    /// Readiness policy.
    pub health: Health,
    /// Drain policy.
    pub drain: Drain,
    /// Hot-swap capability.
    pub hot_swap: HotSwap,
    /// Files that make up this module, with hashes.
    #[serde(default)]
    pub files: Vec<FileEntry>,
    /// Release signature; absent only for a local development build.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<Signature>,
}

/// Why a manifest was rejected.
///
/// Every variant names the §2 rule it enforces, because the host logs this text
/// verbatim and an operator has to be able to act on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestError {
    /// `schema` is not [`MANIFEST_SCHEMA`].
    UnsupportedSchema {
        /// The value found in the document.
        found: u32,
    },
    /// `id` is empty or contains characters that are unsafe in a path.
    InvalidId {
        /// The offending id.
        id: String,
    },
    /// `kind` does not own routes but the manifest declares some.
    KindHasNoRoutes {
        /// The declared kind.
        kind: ModuleKind,
    },
    /// A `native-module` / `core-service` declares no routes at all.
    KindNeedsRoutes {
        /// The declared kind.
        kind: ModuleKind,
    },
    /// `provides` / `requires` entry is not `name@major`.
    InvalidCapability {
        /// The offending string.
        cap: String,
    },
    /// The same capability is provided twice.
    DuplicateProvide {
        /// The duplicated string.
        cap: String,
    },
    /// `protocol.contracts` is not [`CONTRACT_RANGE`].
    ContractRangeMismatch {
        /// The declared range.
        found: String,
    },
    /// `protocol.sdk` is not [`SDK_GENERATION`].
    SdkMismatch {
        /// The declared generation.
        found: String,
    },
    /// `storage.read` grants `"*"` together with explicit columns.
    WildcardWithColumns {
        /// The table with the confusing grant.
        table: String,
    },
    /// `storage.read` grants an empty column list, which denies everything while
    /// looking like a grant.
    EmptyColumnGrant {
        /// The table with the empty grant.
        table: String,
    },
    /// `permissions.net` contains something that is not a bare host.
    InvalidNetHost {
        /// The offending entry.
        host: String,
    },
    /// `permissions.exec` contains a program that is not in the §2 list.
    DisallowedExec {
        /// The offending program.
        program: String,
    },
    /// A sensitive config key was granted through a wildcard.
    SensitiveConfigWildcard,
    /// `produces` / `requires` name the same capability.
    SelfDependency {
        /// The capability the module both provides and requires.
        cap: String,
    },
    /// §2: host and storaged are always `restart-only`.
    HotSwapMustBeRestartOnly {
        /// The module id.
        id: String,
    },
    /// §2: `drain.mode: tasks` is only meaningful for checkpointed modules.
    TasksDrainWithoutTaskKind,
    /// `entry` escapes the module directory or is absolute.
    UnsafeEntry {
        /// The offending entry.
        entry: String,
    },
    /// A `files[].path` escapes the module directory or is absolute.
    UnsafeFilePath {
        /// The offending path.
        path: String,
    },
    /// A `files[].sha256` is not 64 lower-case hex characters.
    InvalidSha256 {
        /// The offending value.
        sha256: String,
    },
    /// `entry` does not appear in `files`, so its hash is unverified.
    EntryNotHashed {
        /// The entry path.
        entry: String,
    },
    /// The signature is present but not ed25519.
    UnsupportedSignatureAlgorithm {
        /// The declared algorithm.
        alg: String,
    },
    /// `resources.rss_soft_mb` is zero, which would make the module unstartable.
    ZeroRssBudget,
}

impl fmt::Display for ManifestError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ManifestError::UnsupportedSchema { found } => write!(
                formatter,
                "manifest schema {found} is not supported (this build implements {MANIFEST_SCHEMA})"
            ),
            ManifestError::InvalidId { id } => write!(
                formatter,
                "module id `{id}` is not a valid directory name (lower-case letters, digits, `-` and `_`)"
            ),
            ManifestError::KindHasNoRoutes { kind } => write!(
                formatter,
                "kind `{}` does not own public routes, yet the manifest declares some (03 section 2)",
                kind.as_str()
            ),
            ManifestError::KindNeedsRoutes { kind } => write!(
                formatter,
                "kind `{}` must declare its routes; the host cannot activate a route owner without them (03 section 1)",
                kind.as_str()
            ),
            ManifestError::InvalidCapability { cap } => write!(
                formatter,
                "capability `{cap}` is not in `name@major` form (03 section 2)"
            ),
            ManifestError::DuplicateProvide { cap } => {
                write!(formatter, "capability `{cap}` is provided twice")
            }
            ManifestError::ContractRangeMismatch { found } => write!(
                formatter,
                "protocol.contracts `{found}` does not match the required range `{CONTRACT_RANGE}`"
            ),
            ManifestError::SdkMismatch { found } => write!(
                formatter,
                "protocol.sdk `{found}` is not the supported SDK generation `{SDK_GENERATION}`"
            ),
            ManifestError::WildcardWithColumns { table } => write!(
                formatter,
                "storage.read for `{table}` mixes `*` with explicit columns; `*` already covers every column"
            ),
            ManifestError::EmptyColumnGrant { table } => write!(
                formatter,
                "storage.read for `{table}` grants no columns, which denies every read; use `[\"*\"]` or list columns"
            ),
            ManifestError::InvalidNetHost { host } => write!(
                formatter,
                "permissions.net entry `{host}` is not a bare host name (no scheme, no path)"
            ),
            ManifestError::DisallowedExec { program } => write!(
                formatter,
                "permissions.exec `{program}` is not one of ffmpeg / ffprobe / docker / sh (03 section 2)"
            ),
            ManifestError::SensitiveConfigWildcard => formatter.write_str(
                "a sensitive config key (tmdb_access_token, auth_*) must be listed explicitly, never via a wildcard (03 section 2)",
            ),
            ManifestError::SelfDependency { cap } => write!(
                formatter,
                "capability `{cap}` is both provided and required"
            ),
            ManifestError::HotSwapMustBeRestartOnly { id } => write!(
                formatter,
                "`{id}` must declare hot_swap `restart-only` (03 section 2: host and storaged are always restart-only)"
            ),
            ManifestError::TasksDrainWithoutTaskKind => formatter.write_str(
                "drain.mode `tasks` requires a checkpointed module (scan / metadata / backup / updater)",
            ),
            ManifestError::UnsafeEntry { entry } => write!(
                formatter,
                "entry `{entry}` must be a relative path inside the module directory"
            ),
            ManifestError::UnsafeFilePath { path } => write!(
                formatter,
                "files path `{path}` must be a relative path inside the module directory"
            ),
            ManifestError::InvalidSha256 { sha256 } => write!(
                formatter,
                "sha256 `{sha256}` must be 64 lower-case hex characters"
            ),
            ManifestError::EntryNotHashed { entry } => write!(
                formatter,
                "entry `{entry}` is not listed in files, so its sha256 cannot be verified"
            ),
            ManifestError::UnsupportedSignatureAlgorithm { alg } => write!(
                formatter,
                "signature algorithm `{alg}` is not supported (only ed25519)"
            ),
            ManifestError::ZeroRssBudget => {
                formatter.write_str("resources.rss_soft_mb must be greater than zero")
            }
        }
    }
}

impl std::error::Error for ManifestError {}

/// Module ids that must always be `restart-only` (`03 §2`).
const RESTART_ONLY_IDS: &[&str] = &["host", "storaged"];

/// Modules whose `drain.mode` may be `tasks` (`03 §2`).
const CHECKPOINTED_IDS: &[&str] = &["scan", "metadata", "backup", "updater"];

/// Programs `03 §2` allows in `permissions.exec`.
const ALLOWED_EXEC: &[&str] = &["ffmpeg", "ffprobe", "docker", "sh"];

impl ModuleManifest {
    /// Parses and validates a `module.json` document.
    ///
    /// # Errors
    ///
    /// Returns the serde error for malformed JSON, or [`ManifestError`] for a
    /// document that parses but violates `03 §2`.
    pub fn from_json(text: &str) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let manifest: Self = serde_json::from_str(text)?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Checks every rule `03-contracts.md` §2 states in prose.
    ///
    /// # Errors
    ///
    /// Returns the first rule the manifest breaks.
    pub fn validate(&self) -> Result<(), ManifestError> {
        if self.schema != MANIFEST_SCHEMA {
            return Err(ManifestError::UnsupportedSchema { found: self.schema });
        }
        if !is_valid_module_id(&self.id) {
            return Err(ManifestError::InvalidId {
                id: self.id.clone(),
            });
        }
        if !self.kind.owns_routes() && !self.routes.is_empty() {
            return Err(ManifestError::KindHasNoRoutes { kind: self.kind });
        }
        if self.kind.requires_routes() && self.routes.is_empty() {
            // `host` owns `/api/version`; every native module owns at least one
            // row. A route owner with no routes would be invisible to the
            // gateway, which is a configuration error rather than a degradation.
            return Err(ManifestError::KindNeedsRoutes { kind: self.kind });
        }
        if !is_safe_relative_path(&self.entry) {
            return Err(ManifestError::UnsafeEntry {
                entry: self.entry.clone(),
            });
        }
        if self.resources.rss_soft_mb == 0 {
            return Err(ManifestError::ZeroRssBudget);
        }
        self.validate_protocol()?;
        self.validate_capabilities()?;
        self.validate_storage()?;
        self.validate_permissions()?;
        self.validate_config_keys()?;
        self.validate_policy()?;
        self.validate_files()?;
        self.validate_signature()?;
        Ok(())
    }

    fn validate_protocol(&self) -> Result<(), ManifestError> {
        if !self.protocol.contracts_match() {
            return Err(ManifestError::ContractRangeMismatch {
                found: self.protocol.contracts.clone(),
            });
        }
        if !self.protocol.sdk_matches() {
            return Err(ManifestError::SdkMismatch {
                found: self.protocol.sdk.clone(),
            });
        }
        Ok(())
    }

    fn validate_capabilities(&self) -> Result<(), ManifestError> {
        let mut provides = BTreeSet::new();
        for cap in &self.provides {
            if Capability::parse(cap).is_none() {
                return Err(ManifestError::InvalidCapability { cap: cap.clone() });
            }
            if !provides.insert(cap.as_str()) {
                return Err(ManifestError::DuplicateProvide { cap: cap.clone() });
            }
        }
        for required in &self.requires {
            if Capability::parse(&required.cap).is_none() {
                return Err(ManifestError::InvalidCapability {
                    cap: required.cap.clone(),
                });
            }
            if self.provides.iter().any(|cap| cap == &required.cap) {
                return Err(ManifestError::SelfDependency {
                    cap: required.cap.clone(),
                });
            }
        }
        Ok(())
    }

    fn validate_storage(&self) -> Result<(), ManifestError> {
        for (table, columns) in self.storage.read.iter() {
            if columns.is_empty() {
                return Err(ManifestError::EmptyColumnGrant {
                    table: table.to_string(),
                });
            }
            if columns.iter().any(|column| column == "*") && columns.len() > 1 {
                return Err(ManifestError::WildcardWithColumns {
                    table: table.to_string(),
                });
            }
        }
        Ok(())
    }

    fn validate_permissions(&self) -> Result<(), ManifestError> {
        for host in &self.permissions.net {
            // A bare host: no scheme, no path, no port. `mt-net` matches on the
            // host component, so anything richer would be silently ignored.
            if host.contains("://") || host.contains('/') || host.trim().is_empty() {
                return Err(ManifestError::InvalidNetHost { host: host.clone() });
            }
        }
        for program in &self.permissions.exec {
            if !ALLOWED_EXEC.contains(&program.as_str()) {
                return Err(ManifestError::DisallowedExec {
                    program: program.clone(),
                });
            }
        }
        Ok(())
    }

    fn validate_config_keys(&self) -> Result<(), ManifestError> {
        // §2: sensitive keys must be listed explicitly. A wildcard cannot be used
        // to reach them, which is why the check is "wildcard plus any sensitive
        // key would be implied" rather than "wildcard is forbidden".
        let wildcard = self.config_keys.iter().any(|key| key.as_str() == "*");
        if wildcard {
            // A wildcard grants everything *except* the sensitive keys, so the
            // rule to enforce is that no sensitive key is also listed (that would
            // be a second, redundant grant) — and more importantly that the
            // wildcard cannot be read as covering them.
            if self.config_keys.iter().any(|key| key.is_sensitive()) {
                return Err(ManifestError::SensitiveConfigWildcard);
            }
        }
        Ok(())
    }

    fn validate_policy(&self) -> Result<(), ManifestError> {
        if RESTART_ONLY_IDS.contains(&self.id.as_str()) && self.hot_swap != HotSwap::RestartOnly {
            return Err(ManifestError::HotSwapMustBeRestartOnly {
                id: self.id.clone(),
            });
        }
        if self.drain.mode == DrainMode::Tasks && !CHECKPOINTED_IDS.contains(&self.id.as_str()) {
            return Err(ManifestError::TasksDrainWithoutTaskKind);
        }
        Ok(())
    }

    fn validate_files(&self) -> Result<(), ManifestError> {
        let mut hashed_entry = false;
        for file in &self.files {
            if !is_safe_relative_path(&file.path) {
                return Err(ManifestError::UnsafeFilePath {
                    path: file.path.clone(),
                });
            }
            if !is_lower_hex_sha256(&file.sha256) {
                return Err(ManifestError::InvalidSha256 {
                    sha256: file.sha256.clone(),
                });
            }
            if file.path == self.entry {
                hashed_entry = true;
            }
        }
        if !self.files.is_empty() && !hashed_entry {
            return Err(ManifestError::EntryNotHashed {
                entry: self.entry.clone(),
            });
        }
        Ok(())
    }

    fn validate_signature(&self) -> Result<(), ManifestError> {
        if let Some(signature) = &self.signature {
            if !signature.is_ed25519() {
                return Err(ManifestError::UnsupportedSignatureAlgorithm {
                    alg: signature.alg.clone(),
                });
            }
        }
        Ok(())
    }

    /// The storage grant in the shape `mt_store::ReadGrant::new` takes.
    ///
    /// Returning an iterator keeps this crate free of an `mt-store` dependency
    /// (which would drag `rusqlite` in and violate red line 3).
    pub fn read_grant(&self) -> impl Iterator<Item = (&str, &[String])> {
        self.storage.read.iter()
    }

    /// Whether this module may call the storaged `command`.
    ///
    /// `storage.commands` entries are prefixes ending in `.*` (e.g. `catalog.*`)
    /// or exact names.
    #[must_use]
    pub fn may_call_command(&self, command: &str) -> bool {
        self.storage.commands.iter().any(|allowed| {
            allowed
                .strip_suffix(".*")
                .map_or(allowed == command, |prefix| command.starts_with(prefix))
        })
    }

    /// Whether this module may read the config `key`.
    #[must_use]
    pub fn may_read_config(&self, key: &str) -> bool {
        self.config_keys.iter().any(|allowed| {
            if allowed.as_str() == "*" {
                // The wildcard never covers sensitive keys (see
                // `validate_config_keys`).
                return !ConfigKey::new(key).is_sensitive();
            }
            allowed.as_str() == key
        })
    }

    /// Whether this module may execute `program`.
    #[must_use]
    pub fn may_exec(&self, program: &str) -> bool {
        self.permissions
            .exec
            .iter()
            .any(|allowed| allowed == program)
    }

    /// Whether this module may reach `host`.
    #[must_use]
    pub fn may_call_host(&self, host: &str) -> bool {
        self.permissions.net.iter().any(|allowed| allowed == host)
    }

    /// Whether the module needs `capability` at start-up.
    #[must_use]
    pub fn requires_capability(&self, capability: &str) -> bool {
        self.requires
            .iter()
            .any(|required| required.cap == capability)
    }

    /// Whether the hot-swap compatibility rules allow replacing `self` with `next`.
    ///
    /// `03 §2`: a differing `state_version` forbids hot swap; so does either side
    /// being `restart-only`. Everything else may swap, provided the capabilities
    /// still resolve (the host checks that separately).
    #[must_use]
    pub fn can_hot_swap_to(&self, next: &Self) -> bool {
        if self.id != next.id {
            return false;
        }
        if self.hot_swap == HotSwap::RestartOnly || next.hot_swap == HotSwap::RestartOnly {
            return false;
        }
        if self.state_version != next.state_version {
            return false;
        }
        // The new generation must keep providing everything this one already
        // provided: a consumer bound to `catalog.read@1` cannot survive a new
        // generation that dropped it.
        self.provides
            .iter()
            .all(|cap| next.provides.iter().any(|other| other == cap))
    }

    /// The manifest's `platform` list as ids.
    pub fn platform_ids(&self) -> impl Iterator<Item = &str> {
        self.platform.iter().map(Platform::as_str)
    }
}

/// `[a-z][a-z0-9_-]*`, never empty, never `.`/`..`.
fn is_valid_module_id(id: &str) -> bool {
    if id.is_empty() || id.len() > 64 {
        return false;
    }
    let mut bytes = id.bytes();
    match bytes.next() {
        Some(first) if first.is_ascii_lowercase() => {}
        _ => return false,
    }
    bytes.all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_'
    })
}

/// A relative, contained path: no leading `/`, no `..` segment, no drive letter.
fn is_safe_relative_path(path: &str) -> bool {
    if path.is_empty() || path.starts_with('/') || path.starts_with('\\') {
        return false;
    }
    if path.contains(':') {
        // Windows drive prefixes have no place in a Linux image.
        return false;
    }
    path.split(['/', '\\'])
        .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

/// 64 lower-case hex characters.
fn is_lower_hex_sha256(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[cfg(test)]
mod tests;
