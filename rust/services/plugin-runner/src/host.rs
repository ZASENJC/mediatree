use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use contracts::manifest::is_sensitive;
use mt_net::{without_credentials, Client, NetError, Request};
use tokio::time::Instant;
use tracing::instrument::WithSubscriber;
use tracing::subscriber::NoSubscriber;
use wasmtime::component::ResourceTable;
use wasmtime_wasi::{WasiCtx, WasiCtxView, WasiView};

use crate::bindings::{host, types};
use crate::cache::{Cache, Clock};
use crate::limits::Limits;
use crate::log::CallLog;

/// Roughly what `mt-net` writes about a failed request. Not every failure is logged there,
/// but each counts as a line.
const LOGGED_FAILURE_BYTES: usize = 300;

/// What every call of one plugin shares.
#[derive(Debug)]
pub struct Shared {
    pub cache: Option<Cache>,
    pub max_ttl_secs: u64,
    pub clock: Arc<dyn Clock>,
}

/// The configuration a call started with; a change applies to later calls.
pub struct Settings {
    pub version: u64,
    pub config: BTreeMap<String, String>,
    /// The longest a request waits for the upstream; a plugin can only ask for less.
    pub timeout: Duration,
    pub client: Client,
}

impl std::fmt::Debug for Settings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut config = self.config.clone();
        for (key, value) in &mut config {
            if is_sensitive(key) {
                *value = "<redacted>".to_string();
            } else if let Some(stripped) = without_credentials(value) {
                *value = stripped;
            }
        }
        f.debug_struct("Settings")
            .field("version", &self.version)
            .field("config", &config)
            .field("timeout", &self.timeout)
            .field("client", &self.client)
            .finish()
    }
}

/// The data of one call's store.
pub struct State {
    pub limits: Limits,
    pub wasi: WasiCtx,
    pub table: ResourceTable,
    pub shared: Arc<Shared>,
    pub settings: Arc<Settings>,
    pub bypass_cache: bool,
    pub deadline: Instant,
    pub log: CallLog,
    /// How the latest request failed, if it did.
    pub failure: Option<NetError>,
}

impl WasiView for State {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

impl Shared {
    fn cached<T>(
        &self,
        operation: impl FnOnce(&Cache, u64) -> io::Result<T>,
    ) -> io::Result<Option<T>> {
        let cache = self.cache.as_ref();
        cache
            .map(|cache| operation(cache, self.clock.now()))
            .transpose()
    }
}

impl State {
    /// Runs a cache operation off the async threads; a failure only costs a cache miss.
    async fn with_cache<T: Send + 'static>(
        &mut self,
        operation: impl FnOnce(&Cache, u64) -> io::Result<T> + Send + 'static,
    ) -> Option<T> {
        let shared = Arc::clone(&self.shared);
        let work = tokio::task::spawn_blocking(move || shared.cached(operation));
        match work.await.map_err(io::Error::other).flatten() {
            Ok(value) => value,
            Err(error) => {
                let line = format!("plugin cache unavailable: {error}");
                self.log.plugin_line(3, &line);
                None
            }
        }
    }
}

impl types::Host for State {}

impl host::Host for State {
    async fn http_fetch(&mut self, req: host::HttpRequest) -> Result<host::HttpResponse, String> {
        let longest = self.settings.timeout;
        let timeout = match u64::from(req.timeout_ms) {
            0 => longest,
            wanted => longest.min(Duration::from_millis(wanted)),
        };
        let request = Request {
            method: req.method,
            url: req.url,
            headers: req.headers,
            body: req.body.map(Into::into),
            timeout: Some(timeout),
        };
        let fetch = self.settings.client.fetch(request, self.deadline);
        // `mt-net` logs why the network failed, which a plugin can cause without end.
        let response = if self.log.is_full() {
            fetch.with_subscriber(NoSubscriber::default()).await
        } else {
            fetch.await
        };
        if response.is_err() {
            self.log.admit(LOGGED_FAILURE_BYTES);
        }
        self.failure = response.as_ref().err().cloned();
        match response {
            Ok(response) => Ok(host::HttpResponse {
                status: response.status,
                headers: response.headers,
                body: response.body.into(),
            }),
            Err(NetError::HostNotAllowed(host)) => Err(format!(
                "主机 `{host}` 不在插件清单 permissions.net 白名单内"
            )),
            Err(error) => Err(error.to_string()),
        }
    }

    async fn cache_get(&mut self, key: String) -> Option<String> {
        if self.bypass_cache {
            return None;
        }
        self.with_cache(move |cache, now| cache.get(&key, now))
            .await
            .flatten()
    }

    /// Writes even when the call bypasses the cache: only reads are skipped.
    async fn cache_put(&mut self, key: String, value: String, ttl_secs: u32) {
        let longest = self.shared.max_ttl_secs;
        let ttl = match u64::from(ttl_secs) {
            0 => longest,
            ttl => ttl.min(longest),
        };
        self.with_cache(move |cache, now| cache.put(&key, value, ttl, now))
            .await;
    }

    async fn log(&mut self, level: u8, message: String) {
        self.log.plugin_line(level, &message);
    }

    async fn config_get(&mut self, key: String) -> Option<String> {
        self.settings.config.get(&key).cloned()
    }

    async fn now_unix(&mut self) -> u64 {
        self.shared.clock.now()
    }
}

#[cfg(test)]
mod tests {
    use mt_net::{Hop, Hosts, Policy, Replay, SendFuture, Source, Transport};

    use super::host::Host;
    use super::*;
    use crate::cache::SystemClock;
    use crate::log::tests::logged;

    fn settings(config: &[(&str, &str)], transport: Arc<dyn Transport>) -> Settings {
        let policy = Policy {
            source: Source::Builtin,
            hosts: Hosts::new(["a.example"]).unwrap(),
            min_interval: Duration::ZERO,
            timeout: Duration::ZERO,
            max_body: 0,
            max_redirects: 0,
        };
        let config = config.iter().copied();
        Settings {
            version: 1,
            config: config
                .map(|(key, value)| (key.into(), value.into()))
                .collect(),
            timeout: Duration::ZERO,
            client: Client::new(transport, policy),
        }
    }

    /// Fails like the real network does, with a line in the log.
    #[derive(Debug)]
    struct Unplugged;

    impl Transport for Unplugged {
        fn send(&self, _: Hop) -> SendFuture<'_> {
            Box::pin(async {
                tracing::warn!("upstream request failed");
                Err(NetError::Timeout)
            })
        }
    }

    #[test]
    fn a_call_cannot_flood_the_log_itself_or_through_its_requests() {
        let (wasi, table) = crate::engine::sandbox();
        let mut state = State {
            limits: Limits::new(0),
            wasi,
            table,
            shared: Arc::new(Shared {
                cache: None,
                max_ttl_secs: 0,
                clock: Arc::new(SystemClock),
            }),
            settings: Arc::new(settings(&[], Arc::new(Unplugged))),
            bypass_cache: false,
            deadline: Instant::now() + Duration::from_secs(60),
            log: CallLog::new("p".to_string()),
            failure: None,
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let written = logged(|| {
            runtime.block_on(async {
                for _ in 0..500 {
                    let request = host::HttpRequest {
                        method: "GET".to_string(),
                        url: "http://a.example/".to_string(),
                        headers: Vec::new(),
                        body: None,
                        timeout_ms: 0,
                    };
                    assert!(state.http_fetch(request).await.is_err());
                    state.log(4, "line".to_string()).await;
                }
            });
            drop(state);
        });
        assert_eq!(written.lines().count(), 201, "{written}");
        assert!(written.contains("已省略 800 条"), "{written}");
    }

    #[test]
    fn debug_output_carries_no_credentials() {
        let values = [
            ("tmdb_access_token", "secret-1"),
            ("tmdb_api_key", "secret-2"),
            ("auth_pass", "secret-3"),
            ("language", "zh-CN"),
            ("javdb_base_url", "https://me:secret-4@a.example/"),
        ];
        let settings = settings(&values, Arc::new(Replay::default()));
        let text = format!("{settings:?}");
        assert!(!text.contains("secret"), "{text}");
        assert!(
            text.contains(r#""tmdb_access_token": "<redacted>""#),
            "{text}"
        );
        assert!(text.contains(r#""language": "zh-CN""#), "{text}");
    }
}
