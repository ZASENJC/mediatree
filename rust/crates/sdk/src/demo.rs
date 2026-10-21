//! The example module the C3 acceptance criteria are proven against.
//!
//! 07-workstreams.md, card C3: "示例模块在两种运行方式下的测试都通过". This module is
//! that example, and it is deliberately small but *not* trivial — it exercises
//! everything the SDK promises to hide:
//!
//! | what | how |
//! |---|---|
//! | a `public` route and an `app` route | `GET /api/demo/ping` (public), `GET /api/demo/items` (app) |
//! | a parametrised route | `GET /api/demo/items/{item_id}` (app) |
//! | a `media` route | `GET /api/demo/stream/{item_id}` (media) |
//! | business state in the module struct | an `AtomicU64` hit counter and a `Mutex<Vec<String>>` item list |
//! | config subscription | `on_config_changed` records the greeting it was granted |
//! | a checkpoint | `state_summary` reports the hit count so a new generation can log the handover |
//!
//! It is a **real module**, shipped in the crate (`pub mod demo`) rather than only in
//! `tests/`, for two reasons: the same code is used by the unit tests, by the
//! UDS integration test and by `examples/example_module.rs`, so "the same module runs
//! both ways" is proven by construction; and a future module author has a worked
//! example of the trait's contract in the crate docs.
//!
//! # State rules it demonstrates (06 red line 4)
//!
//! The counter and the item list live in `DemoModule`'s fields, behind the `Arc` the
//! runner owns. Nothing here is a `static`, so two `DemoModule`s in one process have
//! independent state — which is what lets the tests run in parallel.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::{Path, State};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::Json;
use serde::{Deserialize, Serialize};

use crate::config::ConfigSnapshot;
use crate::module::{Module, Readiness, StateSummary, TaskSummary};
use crate::routes::ModuleRoutes;
use crate::ModuleManifest;

/// The route ids this module declares. Kept as constants so a test can name a route
/// without a string literal that could silently drift from the manifest.
pub mod route_ids {
    /// `GET /api/demo/ping`, `auth: public`.
    pub const PING: &str = "demo.ping";
    /// `GET /api/demo/items`, `auth: app`.
    pub const ITEMS: &str = "demo.items";
    /// `GET /api/demo/items/{item_id}`, `auth: app`.
    pub const ITEM: &str = "demo.item";
    /// `GET /api/demo/stream/{item_id}`, `auth: media`.
    pub const STREAM: &str = "demo.stream";
}

/// The manifest this example module ships.
///
/// It is a valid `module.json` (it passes C2's `ModuleManifest::validate`): a
/// `native-module` with four routes, one `config_key`, a `requests` drain policy and
/// a `state_version` of 1. The routes are **not** rows of `contracts/routes.yaml`,
/// because `demo` is not a production module — `cargo xtask check-routes` only
/// inspects manifests under `rust/modules/`, `rust/plugins/` and `rust/services/`,
/// and this one lives inside the SDK crate.
///
/// # Panics
///
/// Panics only if this crate's own literal JSON stops being a valid manifest, which
/// is a test failure rather than a runtime condition.
#[must_use]
pub fn example_manifest() -> ModuleManifest {
    let json = r#"
{
  "schema": 1,
  "id": "demo",
  "kind": "native-module",
  "version": "1.2.00",
  "platform": ["linux-amd64", "linux-arm64"],
  "entry": "bin/mod-demo",
  "protocol": { "ipc": "http1-uds@1", "contracts": ">=1.0.0, <2.0.0", "sdk": "1" },
  "provides": ["demo.read@1"],
  "requires": [{ "cap": "config.read@1" }],
  "routes": [
    { "id": "demo.ping",   "method": "GET", "path": "/api/demo/ping",                "auth": "public", "timeout_ms": 0, "stream": false },
    { "id": "demo.items",  "method": "GET", "path": "/api/demo/items",               "auth": "app",    "timeout_ms": 120000, "stream": false },
    { "id": "demo.item",   "method": "GET", "path": "/api/demo/items/{item_id}",     "auth": "app",    "timeout_ms": 120000, "stream": false },
    { "id": "demo.stream", "method": "GET", "path": "/api/demo/stream/{item_id}",    "auth": "media",  "timeout_ms": 0, "stream": true }
  ],
  "events": { "publish": [], "subscribe": ["config.changed"] },
  "storage": { "read": {}, "commands": [] },
  "permissions": { "fs": [], "net": [], "exec": [] },
  "config_keys": ["demo_greeting"],
  "state_version": 1,
  "resources": { "rss_soft_mb": 64 },
  "health": { "ready_timeout_ms": 10000 },
  "drain": { "mode": "requests", "timeout_ms": 30000 },
  "hot_swap": "allowed",
  "files": []
}
"#;
    ModuleManifest::from_json(json).expect("the SDK's example manifest is valid (03 section 2)")
}

/// The example module.
#[derive(Debug)]
pub struct DemoModule {
    manifest: ModuleManifest,
    hits: AtomicU64,
    items: Mutex<Vec<String>>,
    greeting: Mutex<Option<String>>,
    readiness: Mutex<Readiness>,
}

impl Default for DemoModule {
    fn default() -> Self {
        Self::new(example_manifest())
    }
}

impl DemoModule {
    /// Builds the module around `manifest`, with two items and no greeting yet.
    #[must_use]
    pub fn new(manifest: ModuleManifest) -> Self {
        Self {
            manifest,
            hits: AtomicU64::new(0),
            items: Mutex::new(vec!["alpha".to_string(), "beta".to_string()]),
            greeting: Mutex::new(None),
            readiness: Mutex::new(Readiness::Ready),
        }
    }

    /// The module as the runner wants it: behind an `Arc`.
    #[must_use]
    pub fn shared(manifest: ModuleManifest) -> Arc<Self> {
        Arc::new(Self::new(manifest))
    }

    /// Requests served since start. What `state_summary` hands over.
    #[must_use]
    pub fn hits(&self) -> u64 {
        self.hits.load(Ordering::Relaxed)
    }

    /// The greeting granted by the last config read, if any.
    #[must_use]
    pub fn greeting(&self) -> Option<String> {
        self.greeting
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Makes the module report `readiness`, so a test can drive `/internal/ready`.
    pub fn set_readiness(&self, readiness: Readiness) {
        *self
            .readiness
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = readiness;
    }

    /// Replaces the item list, for a test that wants a specific body.
    pub fn set_items(&self, items: Vec<String>) {
        *self
            .items
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = items;
    }

    fn lock_items(&self) -> std::sync::MutexGuard<'_, Vec<String>> {
        self.items
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// One item's JSON body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    /// 1-based position, so `GET /api/demo/items/1` is `alpha`.
    pub item_id: u64,
    /// The item's name.
    pub name: String,
}

/// The `GET /api/demo/items` body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemList {
    /// Every item.
    pub items: Vec<Item>,
}

impl Module for DemoModule {
    fn manifest(&self) -> &ModuleManifest {
        &self.manifest
    }

    fn routes(self: Arc<Self>) -> ModuleRoutes {
        ModuleRoutes::new()
            .route(
                route_ids::PING,
                "GET",
                "/api/demo/ping",
                get(ping).with_state::<()>(Arc::clone(&self)),
            )
            .route(
                route_ids::ITEMS,
                "GET",
                "/api/demo/items",
                get(list_items).with_state::<()>(Arc::clone(&self)),
            )
            .route(
                route_ids::ITEM,
                "GET",
                "/api/demo/items/{item_id}",
                get(get_item).with_state::<()>(Arc::clone(&self)),
            )
            .route(
                route_ids::STREAM,
                "GET",
                "/api/demo/stream/{item_id}",
                get(stream_item).with_state::<()>(Arc::clone(&self)),
            )
    }

    fn readiness(&self) -> Readiness {
        self.readiness
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn state_summary(&self) -> StateSummary {
        StateSummary::with_checkpoint(serde_json::json!({ "hits": self.hits() }))
    }

    fn tasks(&self) -> Vec<TaskSummary> {
        // No long-running tasks in the example; a real `mode: tasks` module returns
        // its scan/scrape tasks here (03 §6).
        Vec::new()
    }

    fn on_config_changed(&self, config: &ConfigSnapshot) {
        let greeting = config.string("demo_greeting").map(str::to_owned);
        *self
            .greeting
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = greeting;
    }
}

/// `GET /api/demo/ping` — the `public` route.
async fn ping(State(module): State<Arc<DemoModule>>) -> impl IntoResponse {
    module.hits.fetch_add(1, Ordering::Relaxed);
    Json(serde_json::json!({
        "pong": true,
        "greeting": module.greeting(),
    }))
}

/// `GET /api/demo/items`.
async fn list_items(State(module): State<Arc<DemoModule>>) -> impl IntoResponse {
    module.hits.fetch_add(1, Ordering::Relaxed);
    let items = module
        .lock_items()
        .iter()
        .enumerate()
        .map(|(index, name)| Item {
            item_id: index as u64 + 1,
            name: name.clone(),
        })
        .collect();
    Json(ItemList { items })
}

/// `GET /api/demo/items/{item_id}` — a parametrised route.
async fn get_item(
    State(module): State<Arc<DemoModule>>,
    Path(item_id): Path<u64>,
) -> impl IntoResponse {
    module.hits.fetch_add(1, Ordering::Relaxed);
    let items = module.lock_items();
    match items.get(item_id.saturating_sub(1) as usize) {
        Some(name) if item_id > 0 => Json(Item {
            item_id,
            name: name.clone(),
        })
        .into_response(),
        _ => (
            axum::http::StatusCode::NOT_FOUND,
            Json(contracts::error::ErrorEnvelope::not_found()),
        )
            .into_response(),
    }
}

/// `GET /api/demo/stream/{item_id}` — the `media` route, and the streaming body.
///
/// Released as a small chunked body so a test can assert that the in-flight counter
/// is held by the body rather than by the handler future, which is what 04 §2 step 6
/// needs for a long Range read.
async fn stream_item(
    State(module): State<Arc<DemoModule>>,
    Path(item_id): Path<u64>,
) -> impl IntoResponse {
    module.hits.fetch_add(1, Ordering::Relaxed);
    let body = format!("demo-stream:{item_id}");
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; charset=utf-8",
        )],
        body,
    )
}
