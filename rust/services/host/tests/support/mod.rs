//! A host state with stand-in module processes, driven through the real router.
#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use contracts::manifest::ModuleKind;
use contracts::ModuleManifest;
use host::application::Application;
use host::capabilities::Registry;
use host::config::{Config, ConfigFile};
use host::events::EventLog;
use host::http::{router, AppState};
use host::identity::RootKey;
use host::lifecycle::Policy;
use host::plugins::Plugins;
use host::runtime_db::RuntimeDb;
use host::supervisor::{HostPaths, ModuleSpec, Recorder, Supervisor};
use host::tasks::Tasks;
use host::version::{CurrentSource, VersionState};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

pub const TMDB_TOKEN: &str = "replay-corpus-token-0123456789abcdef";

pub struct Harness {
    pub state: Arc<AppState>,
    pub data_dir: PathBuf,
    _dir: tempfile::TempDir,
}

/// A manifest that validates; `edit` adjusts it.
pub fn manifest(id: &str, kind: &str, edit: impl FnOnce(&mut Value)) -> ModuleManifest {
    let routes = if kind == "native-module" {
        json!([{ "id": format!("{id}.demo"), "method": "GET", "path": format!("/api/{id}"),
                 "auth": "app", "timeout_ms": 1000, "stream": false }])
    } else {
        json!([])
    };
    let mut document = json!({
        "schema": 1, "id": id, "kind": kind, "version": "1.2.00",
        "platform": ["linux-amd64", "linux-arm64"], "entry": format!("bin/mod-{id}"),
        "protocol": { "ipc": "http1-uds@1", "contracts": ">=1.0.0, <2.0.0", "sdk": "1" },
        "provides": [], "requires": [], "routes": routes,
        "events": { "publish": [], "subscribe": [] },
        "storage": { "read": {}, "commands": [] },
        "permissions": { "fs": [], "net": [], "exec": [] },
        "config_keys": [], "state_version": 1, "resources": { "rss_soft_mb": 64 },
        "health": { "ready_timeout_ms": 10000 },
        "drain": { "mode": "requests", "timeout_ms": 30000 },
        "hot_swap": "restart-only", "files": []
    });
    edit(&mut document);
    ModuleManifest::from_json(&document.to_string()).expect("manifest")
}

pub fn sleeper(manifest: ModuleManifest) -> ModuleSpec {
    let policy = if manifest.kind == ModuleKind::CoreService {
        Policy::CoreService
    } else {
        Policy::Supervised
    };
    ModuleSpec::new(manifest, "/bin/sh", policy).with_args(["-c", "exec sleep 300"])
}

impl Harness {
    /// A configured instance with no modules.
    pub async fn new() -> Self {
        Self::with(|config| {
            config.auth_user = "admin".to_string();
            config.auth_password_hash = "stored-hash".to_string();
            config.tmdb_access_token = TMDB_TOKEN.to_string();
        })
        .await
    }

    /// Starts from a `config.json` holding `edit`'s result; an untouched one is not written.
    pub async fn with(edit: impl FnOnce(&mut Config)) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let data_dir = dir.path().to_path_buf();
        let path = data_dir.join("config.json");
        let mut settings = Config::default();
        edit(&mut settings);
        if settings != Config::default() {
            std::fs::write(&path, settings.to_file_bytes()).expect("write");
        }
        let config = ConfigFile::load(&path).expect("config");

        let paths = HostPaths::for_data_dir(&data_dir).with_run_root(data_dir.join("run"));
        let mut registry = Registry::new(&paths.run_root);
        registry.register_host(&paths.host_socket);
        let supervisor = Supervisor::without_probes(paths, RootKey::from_bytes([9; 32]));
        let runtime = RuntimeDb::open(&data_dir).expect("runtime.db");
        let runtime = Arc::new(std::sync::Mutex::new(runtime));
        let capabilities = Arc::new(std::sync::Mutex::new(registry));
        let events = EventLog::new(Arc::clone(&runtime));
        let plugins = Plugins::new(
            Application::new(data_dir.join("app")),
            &data_dir,
            true,
            supervisor.clone(),
            Arc::clone(&capabilities),
            events.clone(),
        );
        let state = Arc::new(AppState {
            config: std::sync::Mutex::new(config),
            version: VersionState::new("1.1.01", "1.1.01", CurrentSource::Base),
            capabilities,
            plugins,
            tasks: Tasks::open(Arc::clone(&runtime)).expect("tasks"),
            events,
            runtime,
            supervisor: supervisor.clone(),
            had_admin: false,
            restart: tokio::sync::Notify::new(),
        });
        supervisor
            .install_recorder(Recorder {
                events: Some(state.events.clone()),
                log: None,
                registry: Some(Arc::clone(&state.capabilities)),
                tasks: Some(state.tasks.clone()),
            })
            .await;
        Self {
            state,
            data_dir,
            _dir: dir,
        }
    }

    /// Declares, starts and marks ready a stand-in for `manifest`.
    pub async fn run(&self, manifest: ModuleManifest) {
        let id = manifest.id.clone();
        self.state
            .capabilities
            .lock()
            .expect("registry")
            .register_manifest(&manifest)
            .expect("register");
        let supervisor = &self.state.supervisor;
        supervisor.declare(sleeper(manifest)).await;
        supervisor.start(&id).await.expect("start");
        supervisor.record_ready_probe(&id, 1, true).await;
    }

    /// Kills the module's process and waits until the host has noticed.
    pub async fn crash(&self, module: &str) {
        let supervisor = &self.state.supervisor;
        let pid = supervisor.process_pid(module).await.expect("process");
        let killed = std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .status();
        assert!(killed.expect("kill").success());
        let limit = std::time::Duration::from_secs(5);
        wait_for("the crash to be noticed", limit, async || {
            supervisor.process_pid(module).await != Some(pid)
        })
        .await;
    }

    pub async fn run_gateway(&self) {
        self.run(manifest("gateway", "core-service", |_| {})).await;
    }

    pub fn token(&self, module: &str, generation: u64) -> String {
        self.state.supervisor.root_key().token(module, generation)
    }

    /// Sends a public request the way the gateway forwards it.
    pub async fn public(
        &self,
        method: Method,
        uri: &str,
        level: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header("x-mt-internal-token", self.token("host", 1));
        if let Some(level) = level {
            request = request.header("x-mt-auth", level);
        }
        self.send(request, body).await
    }

    /// Sends an internal request as generation 1 of `module`.
    pub async fn internal(
        &self,
        module: &str,
        method: Method,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        self.send(self.signed(module, 1, method, uri), body).await
    }

    pub fn signed(
        &self,
        module: &str,
        generation: u64,
        method: Method,
        uri: &str,
    ) -> axum::http::request::Builder {
        Request::builder()
            .method(method)
            .uri(uri)
            .header("x-mt-module", format!("{module}@{generation}"))
            .header("x-mt-internal-token", self.token(module, generation))
    }

    pub async fn send(
        &self,
        request: axum::http::request::Builder,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let response = self.open(request, body).await;
        let status = response.status();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        let value = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
        (status, value)
    }

    /// Sends a request and returns the response with its body still open.
    pub async fn open(
        &self,
        request: axum::http::request::Builder,
        body: Option<Value>,
    ) -> axum::response::Response {
        let request = match body {
            Some(body) => request
                .header("content-type", "application/json")
                .body(Body::from(body.to_string())),
            None => request.body(Body::empty()),
        }
        .expect("request");
        router(Arc::clone(&self.state))
            .oneshot(request)
            .await
            .expect("response")
    }
}

/// Reads one frame of a stream, or `None` when nothing arrives within `wait`.
pub async fn next_frame(body: &mut Body, wait: std::time::Duration) -> Option<String> {
    let frame = tokio::time::timeout(wait, body.frame()).await.ok()??;
    let data = frame.expect("frame").into_data().expect("data frame");
    Some(String::from_utf8(data.to_vec()).expect("utf8"))
}

/// Repeats `check` until it holds.
pub async fn wait_for(what: &str, limit: std::time::Duration, check: impl AsyncFn() -> bool) {
    let deadline = std::time::Instant::now() + limit;
    while !check().await {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}
