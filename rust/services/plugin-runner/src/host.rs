use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use contracts::manifest::is_sensitive;
use mt_net::{Client, NetError, Request};
use tokio::time::Instant;
use wasmtime::component::ResourceTable;
use wasmtime_wasi::{WasiCtx, WasiCtxView, WasiView};

use crate::bindings::{host, types};
use crate::cache::{Cache, Clock};
use crate::limits::Limits;

const MAX_LOG_CHARS: usize = 2000;

/// What every call of one plugin shares.
#[derive(Debug)]
pub struct Shared {
    pub id: String,
    pub cache: Option<Cache>,
    pub max_ttl_secs: u64,
    pub clock: Arc<dyn Clock>,
}

/// The configuration a call started with; a change applies to later calls.
pub struct Settings {
    pub version: u64,
    pub config: BTreeMap<String, String>,
    pub client: Client,
}

impl std::fmt::Debug for Settings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut config = self.config.clone();
        for (key, value) in &mut config {
            if is_sensitive(key) {
                *value = "<redacted>".to_string();
            }
        }
        f.debug_struct("Settings")
            .field("version", &self.version)
            .field("config", &config)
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
    /// Runs a cache operation off the async threads; a failure only costs a cache miss.
    async fn with_cache<T: Send + 'static>(
        self: Arc<Self>,
        operation: impl FnOnce(&Cache, u64) -> io::Result<T> + Send + 'static,
    ) -> Option<T> {
        self.cache.as_ref()?;
        let run = move || match operation(self.cache.as_ref()?, self.clock.now()) {
            Ok(value) => Some(value),
            Err(error) => {
                tracing::warn!(plugin = %self.id, %error, "plugin cache unavailable");
                None
            }
        };
        tokio::task::spawn_blocking(run).await.ok()?
    }
}

impl types::Host for State {}

impl host::Host for State {
    async fn http_fetch(&mut self, req: host::HttpRequest) -> Result<host::HttpResponse, String> {
        let request = Request {
            method: req.method,
            url: req.url,
            headers: req.headers,
            body: req.body.map(Into::into),
            timeout: (req.timeout_ms > 0).then(|| Duration::from_millis(u64::from(req.timeout_ms))),
        };
        let response = self.settings.client.fetch(request, self.deadline).await;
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
        Arc::clone(&self.shared)
            .with_cache(move |cache, now| cache.get(&key, now))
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
        Arc::clone(&self.shared)
            .with_cache(move |cache, now| cache.put(&key, value, ttl, now))
            .await;
    }

    async fn log(&mut self, level: u8, message: String) {
        let plugin = &self.shared.id;
        let message: String = message.chars().take(MAX_LOG_CHARS).collect();
        match level {
            0 => tracing::trace!(%plugin, "{message}"),
            1 => tracing::debug!(%plugin, "{message}"),
            2 => tracing::info!(%plugin, "{message}"),
            3 => tracing::warn!(%plugin, "{message}"),
            _ => tracing::error!(%plugin, "{message}"),
        }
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
    use mt_net::{Hosts, Policy, Replay, Source};

    use super::*;

    #[test]
    fn debug_output_carries_no_credentials() {
        let policy = Policy {
            source: Source::Builtin,
            hosts: Hosts::default(),
            min_interval: Duration::ZERO,
            timeout: Duration::ZERO,
            max_body: 0,
            max_redirects: 0,
        };
        let values = [
            ("tmdb_access_token", "secret-1"),
            ("tmdb_api_key", "secret-2"),
            ("auth_pass", "secret-3"),
            ("language", "zh-CN"),
        ];
        let settings = Settings {
            version: 1,
            config: BTreeMap::from(values.map(|(key, value)| (key.into(), value.into()))),
            client: Client::new(Arc::new(Replay::default()), policy),
        };
        let text = format!("{settings:?}");
        assert!(!text.contains("secret"), "{text}");
        assert!(
            text.contains(r#""tmdb_access_token": "<redacted>""#),
            "{text}"
        );
        assert!(text.contains(r#""language": "zh-CN""#), "{text}");
    }
}
