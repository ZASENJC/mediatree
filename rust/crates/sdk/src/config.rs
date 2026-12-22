//! Config reading and subscription (03-contracts.md §3.4).
//!
//! 03 §3.4 lists `/internal/config` as "读取并订阅配置". The subscription half is
//! the `config.changed` event (02 §3.2: "所有模块 → 刷新运行时配置"), which the host
//! publishes and modules consume through
//! `/internal/events/subscribe` (03 §3.4, NDJSON stream).
//!
//! # The two halves
//!
//! * [`ConfigSnapshot`] — what a module sees: the granted keys of one config
//!   version. Built by [`ConfigFilter::apply`] from whatever shape the host sent.
//! * [`ConfigWatcher`] — a task that reads the config, calls
//!   [`crate::Module::on_config_changed`], then keeps re-reading it whenever the
//!   host announces a change. [`ConfigWatcher::start`] is non-blocking: it reads
//!   once, then spawns the subscription loop.
//!
//! # Response shapes
//!
//! `{"version": 7, "config": {"key": …}}`, or the bare map. `version` is optional and
//! unknown fields are ignored.
//!
//! # Subscription
//!
//! `/internal/events/subscribe?types=config.changed` is a long-lived NDJSON stream
//! (03 §3.4). The watcher's spawned loop reads it and, on each `config.changed`, re-reads
//! the config. Re-reading rather than carrying the payload is deliberate: the config
//! document is small, the event is only a signal (02 §3.2 names no payload), and a
//! re-read is idempotent — which is what 02 §3.2 demands of every event handler.
//!
//! A dropped stream is not fatal: the watcher reconnects with a backoff, because the
//! host restarting must not leave every module on stale config until it is restarted
//! too.
//!
//! # What a module may read
//!
//! Only the keys its manifest grants (03 §2, `config_keys`). [`ConfigFilter`] is that
//! rule; `*` grants everything except the sensitive keys
//! ([`contracts::manifest::is_sensitive`]), which must be listed explicitly. This mirrors
//! `ModuleManifest::may_read_config` and is applied **module-side as well** so a
//! snapshot handed to [`crate::Module::on_config_changed`] cannot contain more than
//! the manifest allows, even if the host is buggy or a test injects a full document.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use contracts::manifest::is_sensitive;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tracing::{debug, info, warn};

use crate::client::{ClientError, InternalClient};
use crate::internal::ModuleProbe;
use crate::platform::Host;

/// The path of the config read endpoint (03 §3.4).
pub const CONFIG_PATH: &str = "/internal/config";

const TMDB_TOKEN_PATH: &str = "/internal/config/tmdb-token";

/// The path of the event subscription endpoint (03 §3.4).
pub const SUBSCRIBE_PATH: &str = "/internal/events/subscribe";

/// The event type that means "reload the config" (02 §3.2).
pub const CONFIG_CHANGED: &str = "config.changed";

/// How long to wait before re-dialling the event stream after a disconnect.
pub const RECONNECT_DELAY: Duration = Duration::from_secs(1);

/// Why config could not be read or decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    /// The transport or status failed.
    Client(ClientError),
    /// The body parsed but was neither a bare object nor `{"config": {...}}`.
    Shape {
        /// What the decoder said.
        reason: String,
    },
}

impl From<ClientError> for ConfigError {
    fn from(error: ClientError) -> Self {
        ConfigError::Client(error)
    }
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConfigError::Client(error) => write!(formatter, "{error}"),
            ConfigError::Shape { reason } => write!(
                formatter,
                "the host's /internal/config answer is neither a bare object nor {{\"config\":{{...}}}}: \
                 {reason}"
            ),
        }
    }
}

impl std::error::Error for ConfigError {}

/// One config version, as a module sees it.
///
/// `version` is `None` when the host did not send one: 03 §3.4 does not require it,
/// and a module must not invent a version number that would then differ from the
/// host's.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigSnapshot {
    /// Host-assigned version, when present. `None` means "unstamped".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
    /// The granted keys, in the document's own order (`preserve_order`).
    pub values: serde_json::Map<String, serde_json::Value>,
}

/// Credentials are shown as `<redacted>`.
impl std::fmt::Debug for ConfigSnapshot {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut values = self.values.clone();
        for (key, value) in &mut values {
            if is_sensitive(key) {
                *value = "<redacted>".into();
            }
        }
        formatter
            .debug_struct("ConfigSnapshot")
            .field("version", &self.version)
            .field("values", &values)
            .finish()
    }
}

impl ConfigSnapshot {
    /// An empty snapshot, for a module started without a host.
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Whether nothing was granted.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// Number of granted keys.
    #[must_use]
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// The raw value of `key`, if granted.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&serde_json::Value> {
        self.values.get(key)
    }

    /// `key` as a string, if granted and a string.
    #[must_use]
    pub fn string(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(serde_json::Value::as_str)
    }

    /// `key` as an integer, if granted and an integer.
    #[must_use]
    pub fn integer(&self, key: &str) -> Option<i64> {
        self.get(key).and_then(serde_json::Value::as_i64)
    }

    /// `key` as a boolean, if granted and a boolean.
    #[must_use]
    pub fn boolean(&self, key: &str) -> Option<bool> {
        self.get(key).and_then(serde_json::Value::as_bool)
    }

    /// The granted keys, sorted, for a log line or an assertion.
    #[must_use]
    pub fn keys(&self) -> Vec<&str> {
        let mut keys: Vec<&str> = self.values.keys().map(String::as_str).collect();
        keys.sort_unstable();
        keys
    }
}

/// The document the host actually sends, in either supported shape.
///
/// `#[serde(untagged)]` tries the wrapper first: `{"config": {...}}` would also fit
/// [`ConfigDocument::Bare`] as a map with one key named `config`, so the order of the
/// variants *is* the disambiguation rule. A `config` key that is not an object falls
/// through to `Bare`, which keeps a hypothetical config key named `config` readable.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum ConfigDocument {
    /// `{"version": 3, "config": {...}}`
    Wrapped {
        /// Optional host version.
        #[serde(default)]
        version: Option<u64>,
        /// The config object.
        config: serde_json::Map<String, serde_json::Value>,
    },
    /// `{"key": ...}`
    Bare(serde_json::Map<String, serde_json::Value>),
}

impl ConfigDocument {
    /// Parses a body in either supported shape.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Shape`] when the body is valid JSON but neither shape.
    pub fn parse(body: &[u8]) -> Result<Self, ConfigError> {
        serde_json::from_slice(body).map_err(|error| ConfigError::Shape {
            reason: error.to_string(),
        })
    }

    /// Splits the document into a version and a values map.
    #[must_use]
    pub fn into_parts(self) -> (Option<u64>, serde_json::Map<String, serde_json::Value>) {
        match self {
            ConfigDocument::Wrapped { version, config } => (version, config),
            ConfigDocument::Bare(values) => (None, values),
        }
    }
}

/// The `config_keys` rule of 03 §2, applied module-side.
///
/// `ModuleManifest::may_read_config` is the same rule; this type exists so the
/// filter can be computed once and applied to many snapshots without re-walking the
/// manifest, and so the sensitive-key rule lives next to the code that reacts to it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigFilter {
    wildcard: bool,
    keys: BTreeSet<String>,
}

impl ConfigFilter {
    /// Builds the filter from a manifest's `config_keys`.
    #[must_use]
    pub fn from_manifest(manifest: &crate::ModuleManifest) -> Self {
        let mut filter = ConfigFilter::default();
        for key in &manifest.config_keys {
            if key.as_str() == "*" {
                filter.wildcard = true;
            } else {
                filter.keys.insert(key.as_str().to_string());
            }
        }
        filter
    }

    /// Grants nothing; used when a module was started without a manifest.
    #[must_use]
    pub fn none() -> Self {
        Self::default()
    }

    /// Grants exactly `keys`.
    #[must_use]
    pub fn allow<I, S>(keys: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            wildcard: false,
            keys: keys.into_iter().map(Into::into).collect(),
        }
    }

    /// Grants every non-sensitive key.
    #[must_use]
    pub fn allow_all() -> Self {
        Self {
            wildcard: true,
            keys: BTreeSet::new(),
        }
    }

    /// Whether `key` may be read.
    #[must_use]
    pub fn permits(&self, key: &str) -> bool {
        if is_sensitive(key) {
            // A wildcard never covers a sensitive key (03 §2); it must be listed.
            return self.keys.contains(key);
        }
        self.wildcard || self.keys.contains(key)
    }

    /// Applies the filter, producing a snapshot of what the module may see.
    ///
    /// The version is carried through unchanged: filtering keys must not make a
    /// snapshot look like a different config version.
    #[must_use]
    pub fn apply(
        &self,
        version: Option<u64>,
        values: serde_json::Map<String, serde_json::Value>,
    ) -> ConfigSnapshot {
        let mut granted = serde_json::Map::with_capacity(values.len());
        for (key, value) in values {
            if self.permits(&key) {
                granted.insert(key, value);
            }
        }
        ConfigSnapshot {
            version,
            values: granted,
        }
    }
}

/// 当前配置快照。克隆后共享，读取不阻塞更新。
#[derive(Debug, Clone)]
pub struct ConfigHandle {
    current: Arc<watch::Sender<Option<Arc<ConfigSnapshot>>>>,
}

impl Default for ConfigHandle {
    fn default() -> Self {
        Self {
            current: Arc::new(watch::channel(None).0),
        }
    }
}

impl ConfigHandle {
    /// A handle holding `snapshot`.
    #[must_use]
    pub fn new(snapshot: ConfigSnapshot) -> Self {
        let handle = Self::default();
        handle.replace(snapshot);
        handle
    }

    /// The current snapshot; empty until the first successful read.
    #[must_use]
    pub fn snapshot(&self) -> Arc<ConfigSnapshot> {
        self.current.borrow().clone().unwrap_or_default()
    }

    /// Replaces the snapshot and returns the previous one.
    pub fn replace(&self, snapshot: ConfigSnapshot) -> Arc<ConfigSnapshot> {
        self.current
            .send_replace(Some(Arc::new(snapshot)))
            .unwrap_or_default()
    }

    fn is_loaded(&self) -> bool {
        self.current.borrow().is_some()
    }

    /// 等到第一次读到配置。
    pub async fn loaded(&self) {
        let mut current = self.current.subscribe();
        // 发送端在 `self` 里，不会先消失。
        let _ = current.wait_for(Option::is_some).await;
    }
}

/// 模块看到的配置：清单 `config_keys` 授权范围内的快照，随 `config.changed` 更新。
#[derive(Debug, Clone)]
pub struct Config {
    host: Host,
    handle: ConfigHandle,
}

impl Config {
    pub(crate) fn new(host: Host) -> Self {
        Self {
            host,
            handle: ConfigHandle::default(),
        }
    }

    /// 当前快照。一次请求内只取一次，避免前后不一致。
    #[must_use]
    pub fn snapshot(&self) -> Arc<ConfigSnapshot> {
        self.handle.snapshot()
    }

    /// 快照的共享句柄。
    #[must_use]
    pub fn handle(&self) -> &ConfigHandle {
        &self.handle
    }

    /// 写入 TMDB 读取令牌（只有 catalog 和 metadata 有权限），host 落盘后返回新的修订号。
    pub async fn save_tmdb_token(&self, token: &str) -> Result<u64, ClientError> {
        #[derive(Deserialize)]
        struct Answer {
            revision: u64,
        }
        let answer: Answer = self
            .host
            .client()?
            .json(
                axum::http::Method::POST,
                TMDB_TOKEN_PATH,
                Some(&serde_json::json!({ "tmdb_access_token": token })),
            )
            .await?;
        Ok(answer.revision)
    }

    /// 读取一次并订阅变化。没有配置 host 时什么也不做，配置保持为空。
    pub(crate) async fn watch(
        &self,
        filter: ConfigFilter,
        probe: Arc<dyn ModuleProbe>,
    ) -> Option<ConfigWatch> {
        let client = self.host.client().ok()?.clone();
        let mut watcher = ConfigWatcher::new(client, filter);
        watcher.handle = self.handle.clone();
        Some(watcher.start(probe).await)
    }
}

/// A started config watcher, or the reason it could not start.
///
/// Dropping the handle aborts the watcher task: a module process that tears down its
/// SDK should not leave a task re-dialling the host.
#[derive(Debug)]
pub struct ConfigWatch {
    handle: ConfigHandle,
    task: tokio::task::JoinHandle<()>,
}

impl ConfigWatch {
    /// The live snapshot handle.
    #[must_use]
    pub fn handle(&self) -> &ConfigHandle {
        &self.handle
    }

    /// The current snapshot.
    #[must_use]
    pub fn snapshot(&self) -> Arc<ConfigSnapshot> {
        self.handle.snapshot()
    }

    /// Stops the watcher, leaving the last snapshot readable through the handle the
    /// caller already holds.
    pub fn stop(self) {
        self.task.abort();
    }
}

impl Drop for ConfigWatch {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Reads and subscribes to the host's config (03 §3.4).
///
/// Built from an [`InternalClient`] and a [`ConfigFilter`]; [`ConfigWatcher::start`]
/// does one synchronous read (so a module can use the config during its own
/// start-up) and then spawns the subscription loop.
#[derive(Debug, Clone)]
pub struct ConfigWatcher {
    client: InternalClient,
    filter: ConfigFilter,
    initial: ConfigSnapshot,
    handle: ConfigHandle,
}

impl ConfigWatcher {
    /// Builds a watcher.
    #[must_use]
    pub fn new(client: InternalClient, filter: ConfigFilter) -> Self {
        Self {
            client,
            filter,
            initial: ConfigSnapshot::empty(),
            handle: ConfigHandle::default(),
        }
    }

    /// Seeds the snapshot used when the first read fails.
    ///
    /// A module that cannot reach the host at start-up should still start (02 §4:
    /// optional dependencies degrade, they do not crash); it runs on its defaults
    /// and the watcher keeps retrying.
    #[must_use]
    pub fn with_initial(mut self, snapshot: ConfigSnapshot) -> Self {
        self.initial = snapshot;
        self
    }

    /// The filter this watcher applies.
    #[must_use]
    pub fn filter(&self) -> &ConfigFilter {
        &self.filter
    }

    /// Reads the config once and returns the filtered snapshot.
    ///
    /// # Errors
    ///
    /// [`ConfigError`] when the call fails or the body is not one of the two
    /// supported shapes.
    pub async fn read(&self) -> Result<ConfigSnapshot, ConfigError> {
        read_config(&self.client, &self.filter).await
    }

    /// Reads once and spawns the `config.changed` subscription.
    ///
    /// Returns a [`ConfigWatch`] holding the live snapshot; dropping it aborts the
    /// subscription. The first read happens **before** the task is spawned, so a
    /// caller that awaits `start` can immediately use `handle.snapshot()`.
    pub async fn start(self, probe: Arc<dyn ModuleProbe>) -> ConfigWatch {
        let handle = self.handle.clone();
        match self.read().await {
            Ok(snapshot) => {
                info!(
                    keys = snapshot.len(),
                    version = snapshot.version.unwrap_or(0),
                    "read the host config"
                );
                probe.on_config_changed(&snapshot);
                handle.replace(snapshot);
            }
            Err(error) => {
                warn!(
                    code = error.code(),
                    %error,
                    "cannot read the host config at start-up; retrying"
                );
                if !self.initial.is_empty() {
                    handle.replace(self.initial.clone());
                }
            }
        }
        let task_handle = handle.clone();
        let task = tokio::spawn(async move {
            run_subscription(self.client, self.filter, probe, task_handle).await;
        });
        ConfigWatch { handle, task }
    }
}

impl ConfigError {
    /// The machine-readable code.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            ConfigError::Client(error) => error.code(),
            ConfigError::Shape { .. } => "shape",
        }
    }
}

async fn read_config(
    client: &InternalClient,
    filter: &ConfigFilter,
) -> Result<ConfigSnapshot, ConfigError> {
    let bytes = client.get_raw(CONFIG_PATH).await?;
    let (version, values) = ConfigDocument::parse(&bytes)?.into_parts();
    Ok(filter.apply(version, values))
}

/// The subscription loop: dial, read NDJSON, re-read on each `config.changed`.
async fn run_subscription(
    client: InternalClient,
    filter: ConfigFilter,
    probe: Arc<dyn ModuleProbe>,
    handle: ConfigHandle,
) {
    loop {
        match subscribe_once(&client, &probe, &filter, &handle).await {
            Ok(()) => debug!("the config subscription ended; reconnecting"),
            Err(error) => warn!(
                code = error.code(),
                %error,
                "the config subscription failed; retrying in {} seconds",
                RECONNECT_DELAY.as_secs()
            ),
        }
        tokio::time::sleep(RECONNECT_DELAY).await;
    }
}

/// One connection to `/internal/events/subscribe`.
async fn subscribe_once(
    client: &InternalClient,
    probe: &Arc<dyn ModuleProbe>,
    filter: &ConfigFilter,
    handle: &ConfigHandle,
) -> Result<(), ConfigError> {
    let path = format!("{SUBSCRIBE_PATH}?types={CONFIG_CHANGED}");
    let mut stream = client.stream(&path).await?;
    // 断线期间的变化不会重放，所以连上之后先对一次。
    let current = read_config(client, filter).await?;
    if !handle.is_loaded() || *handle.snapshot() != current {
        probe.on_config_changed(&current);
        handle.replace(current);
    }
    let mut lines = crate::client::LineReader::new();
    loop {
        match stream.next_chunk().await? {
            Some(chunk) => {
                for line in lines.push(&chunk) {
                    // Any event on this subscription is `config.changed` (the query
                    // string filtered it), but the type is still parsed so a host
                    // that ignores the filter cannot make us reload on the wrong
                    // event.
                    match serde_json::from_str::<serde_json::Value>(&line) {
                        Ok(event) => {
                            let kind = event
                                .get("type")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or_default();
                            if kind != CONFIG_CHANGED {
                                debug!(kind, "ignoring an event on the config subscription");
                                continue;
                            }
                        }
                        Err(error) => {
                            warn!(%error, "ignoring an unparseable line on the config subscription");
                            continue;
                        }
                    }
                    match read_and_apply(client, filter, probe).await {
                        Ok(snapshot) => {
                            let previous = handle.replace(snapshot);
                            debug!(
                                previous_version = previous.version.unwrap_or(0),
                                "config reloaded after config.changed"
                            );
                        }
                        Err(error) => warn!(
                            code = error.code(),
                            %error,
                            "config.changed arrived but the config could not be re-read; keeping the \
                             previous snapshot"
                        ),
                    }
                }
            }
            None => return Ok(()),
        }
    }
}

/// Reads the config and delivers it to the module.
async fn read_and_apply(
    client: &InternalClient,
    filter: &ConfigFilter,
    probe: &Arc<dyn ModuleProbe>,
) -> Result<ConfigSnapshot, ConfigError> {
    let snapshot = read_config(client, filter).await?;
    // Delivered before the snapshot swap so a handler that runs between the two
    // sees the module's own derived state already updated.
    probe.on_config_changed(&snapshot);
    Ok(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(pairs: &[(&str, serde_json::Value)]) -> serde_json::Map<String, serde_json::Value> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), value.clone()))
            .collect()
    }

    #[test]
    fn both_supported_document_shapes_decode() {
        let wrapped = br#"{"version":3,"config":{"a":1,"b":"x"}}"#;
        let (version, values) = ConfigDocument::parse(wrapped)
            .expect("wrapped shape")
            .into_parts();
        assert_eq!(version, Some(3));
        assert_eq!(values["a"], 1u64);
        assert_eq!(values["b"], "x");

        let bare = br#"{"a":1,"b":"x"}"#;
        let (version, values) = ConfigDocument::parse(bare)
            .expect("bare shape")
            .into_parts();
        assert_eq!(version, None);
        assert_eq!(values["a"], 1u64);
        assert_eq!(values.len(), 2);

        // The wrapper takes precedence: a bare document whose only key is `config`
        // and whose value is an object is read as the wrapper shape, which is why
        // `Wrapped` is listed first in the enum.
        let ambiguous = br#"{"config":{"nested":true}}"#;
        let (_, values) = ConfigDocument::parse(ambiguous)
            .expect("prefers the wrapper")
            .into_parts();
        assert_eq!(values["nested"], true);
        assert!(values.get("config").is_none());

        // A `config` key that is *not* an object falls through to the bare shape, so
        // a module with a config key literally named `config` still works.
        let bare_config_key = br#"{"config":"a string"}"#;
        let (_, values) = ConfigDocument::parse(bare_config_key)
            .expect("falls through to bare")
            .into_parts();
        assert_eq!(values["config"], "a string");
    }

    #[test]
    fn a_non_object_body_is_a_shape_error() {
        let error = ConfigDocument::parse(b"[1,2,3]").expect_err("arrays are not a config");
        assert_eq!(error.code(), "shape");
        assert!(error.to_string().contains("bare object"), "{error}");
        assert!(ConfigDocument::parse(b"not json").is_err());
    }

    #[test]
    fn the_filter_applies_the_manifest_grant() {
        let wildcard = ConfigFilter::allow_all();
        assert!(wildcard.permits("anything"));
        assert!(wildcard.permits("scan_concurrency"));
        // A wildcard never covers a sensitive key (03 §2).
        assert!(!wildcard.permits("tmdb_access_token"));
        assert!(!wildcard.permits("tmdb_api_key"));
        assert!(!wildcard.permits("auth_user"));
        assert!(!wildcard.permits("auth_secret"));
        // ... until it is listed explicitly.
        let explicit = ConfigFilter::allow(["auth_user"]);
        assert!(explicit.permits("auth_user"));
        assert!(!explicit.permits("auth_pass"));

        let filter = ConfigFilter::from_manifest(&crate::example_manifest());
        assert!(filter.permits("demo_greeting"));
        assert!(!filter.permits("scan_concurrency"));

        assert!(!ConfigFilter::none().permits("demo_greeting"));
    }

    #[test]
    fn apply_keeps_only_granted_keys_and_the_version() {
        let filter = ConfigFilter::allow(["demo_greeting"]);
        let snapshot = filter.apply(
            Some(4),
            values(&[
                ("demo_greeting", serde_json::json!("hi")),
                ("scan_concurrency", serde_json::json!(8)),
            ]),
        );
        assert_eq!(snapshot.version, Some(4));
        assert_eq!(snapshot.len(), 1);
        assert_eq!(snapshot.string("demo_greeting"), Some("hi"));
        assert_eq!(snapshot.get("scan_concurrency"), None);
        assert_eq!(snapshot.keys(), vec!["demo_greeting"]);
        assert!(!snapshot.is_empty());

        // Typed accessors return `None` rather than coercing.
        assert_eq!(snapshot.integer("demo_greeting"), None);
        assert_eq!(snapshot.boolean("demo_greeting"), None);
        assert!(ConfigSnapshot::empty().is_empty());
    }

    #[test]
    fn debug_output_hides_credentials() {
        let snapshot = ConfigFilter::allow(["tmdb_api_key", "media_root"]).apply(
            None,
            values(&[
                ("tmdb_api_key", serde_json::json!("legacy-secret")),
                ("media_root", serde_json::json!("/media")),
            ]),
        );
        let shown = format!("{snapshot:?}");
        assert!(!shown.contains("legacy-secret"), "{shown}");
        assert!(shown.contains("<redacted>") && shown.contains("/media"));
    }

    #[test]
    fn the_handle_shares_the_latest_snapshot() {
        let handle = ConfigHandle::new(ConfigSnapshot::empty());
        let observer = handle.clone();
        assert!(observer.snapshot().is_empty());
        let snapshot =
            ConfigFilter::allow(["a"]).apply(None, values(&[("a", serde_json::json!(1))]));
        let previous = handle.replace(snapshot);
        assert!(previous.is_empty());
        assert_eq!(observer.snapshot().integer("a"), Some(1));
        // A second clone sees the same object, not a stale copy.
        assert_eq!(handle.snapshot().integer("a"), Some(1));
    }

    #[test]
    fn config_errors_carry_codes() {
        let error = ConfigError::Client(ClientError::NoHostSocket);
        assert_eq!(error.code(), "no_host_socket");
        assert!(error.to_string().contains("MT_HOST_SOCKET"));
        let error = ConfigError::Shape {
            reason: "nope".to_string(),
        };
        assert_eq!(error.code(), "shape");
        // `From<ClientError>` is what lets `?` work in the read path.
        let converted: ConfigError = ClientError::Timeout {
            path: "/internal/config".to_string(),
        }
        .into();
        assert_eq!(converted.code(), "timeout");
    }

    #[test]
    fn the_event_type_and_paths_match_the_contract() {
        assert_eq!(CONFIG_CHANGED, "config.changed");
        assert_eq!(CONFIG_PATH, "/internal/config");
        assert_eq!(SUBSCRIBE_PATH, "/internal/events/subscribe");
        assert_eq!(
            CONFIG_CHANGED,
            contracts::events::EventType::ConfigChanged.as_str(),
            "the SDK and the event contract disagree about the type"
        );
    }

    #[tokio::test]
    async fn an_unset_timeout_leaves_the_client_default() {
        let token = crate::token::InternalToken::parse(
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        )
        .expect("valid");
        let context =
            crate::ModuleContext::new("demo", 1, token).with_host_socket("/tmp/host.sock");
        let client = InternalClient::from_context(&context).expect("host socket");
        let watcher = ConfigWatcher::new(client, ConfigFilter::none());
        assert_eq!(watcher.filter(), &ConfigFilter::none());
        assert!(
            watcher.read().await.is_err(),
            "there is no host at /tmp/host.sock"
        );
    }
}
