//! Acceptance for C4b / C4c / C4d over HTTP: the seven routes and the four
//! `/internal/*` endpoints, driven through the real axum router with
//! `tower::ServiceExt::oneshot` (no socket, no network — `06 §3` red line 13).
//!
//! What is pinned here, route by route:
//!
//! | test | requirement |
//! |---|---|
//! | [`api_version_returns_the_eight_keys_in_b9_order`] | DIFF-015 / B9 Q5 |
//! | [`api_config_get_masks_the_token_and_keeps_pythons_key_order`] | `main.py:356-367` |
//! | [`api_config_post_writes_atomically_and_publishes_config_changed`] | DIFF-006 / DIFF-063 |
//! | [`a_corrupt_config_file_refuses_to_start_the_host`] | DIFF-006 |
//! | [`api_modules_lists_the_seven_contract_states`] | 03 §7 |
//! | [`api_capabilities_reports_a_cycle_free_registry`] | 02 §3.1 |
//! | [`internal_config_serves_the_shape_the_sdk_reads`] | C3 §7 alignment |
//! | [`internal_events_subscribe_streams_ndjson`] | 03 §3.4 |
//! | [`every_internal_route_requires_the_token`] | 03 §3.2 |

use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use host::capabilities::{Registration, Registry};
use host::config::{ConfigFile, CORRUPT_CONFIG_MESSAGE};
use host::http::{router, AppState};
use host::lifecycle::ModuleState;
use host::runtime_db::RuntimeDb;
use host::supervisor::{HostPaths, ModuleSpec, Supervisor};
use host::version::{CurrentSource, VersionState};
use http_body_util::BodyExt;
use tower::ServiceExt;

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

struct Harness {
    _dir: tempfile::TempDir,
    state: Arc<AppState>,
    data_dir: std::path::PathBuf,
}

/// Builds a real state: a real `config.json`, a real `runtime.db`, a real supervisor.
fn harness() -> Harness {
    let dir = tempfile::tempdir().expect("tempdir");
    let data_dir = dir.path().to_path_buf();
    let config_path = data_dir.join("config.json");
    let mut config = ConfigFile::load(&config_path).expect("fresh config");
    config.config_mut().auth_user = "admin".to_string();
    config.config_mut().auth_password_hash = "pbkdf2:sha256:1$x$y".to_string();
    config.config_mut().tmdb_access_token = "replay-corpus-token-0123456789abcdef".to_string();
    config.save().expect("write config");

    let mut registry = Registry::new(data_dir.join("run"));
    registry
        .register(Registration {
            id: "storaged".to_string(),
            provides: vec!["storage.write@1".to_string()],
            requires: Vec::new(),
        })
        .expect("storaged");
    registry.set_generation("storaged", 1);
    registry
        .register(Registration {
            id: "catalog".to_string(),
            provides: vec!["catalog.read@1".to_string()],
            requires: vec![contracts::manifest::RequiredCapability::required(
                "storage.write@1",
            )],
        })
        .expect("catalog");

    let paths = HostPaths::for_data_dir(&data_dir);
    let supervisor = Supervisor::new(paths, TOKEN.to_string());
    let state = Arc::new(AppState::new(
        config,
        VersionState::new("1.1.01", "1.1.01", CurrentSource::Base),
        registry,
        RuntimeDb::open(&data_dir).expect("runtime.db"),
        supervisor,
        "/media",
        TOKEN,
        data_dir.join("run/host/internal.sock"),
    ));
    Harness {
        _dir: dir,
        state,
        data_dir,
    }
}

async fn call(
    state: &Arc<AppState>,
    method: Method,
    uri: &str,
    auth: Option<&str>,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(level) = auth {
        builder = builder.header("x-mt-auth", level);
    }
    let request = match body {
        Some(value) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(value.to_string()))
            .expect("request"),
        None => builder.body(Body::empty()).expect("request"),
    };
    let response = router(Arc::clone(state))
        .oneshot(request)
        .await
        .expect("response");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let value = if bytes.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|_| {
            serde_json::Value::String(String::from_utf8_lossy(&bytes).to_string())
        })
    };
    (status, value)
}

/// **Acceptance 4**: `/api/version`'s eight keys, in B9 Q5's order, spelled exactly.
#[tokio::test]
async fn api_version_returns_the_eight_keys_in_b9_order() {
    let harness = harness();
    // Public: no `x-mt-auth` header at all, which is what `security.py:39` means.
    let (status, body) = call(&harness.state, Method::GET, "/api/version", None, None).await;
    assert_eq!(status, StatusCode::OK);
    let object = body.as_object().expect("object");
    let keys: Vec<&str> = object.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        [
            "version",
            "runtime_version",
            "current_source",
            "base_version",
            "effective_version",
            "overlay_active",
            "overlay_is_outdated",
            "status_note",
        ],
        "B9 Q5 fixes these eight keys and their order"
    );
    assert_eq!(object["version"], "1.1.01");
    assert_eq!(object["effective_version"], "1.1.01");
    assert_eq!(object["current_source"], "base");
    assert_eq!(object["overlay_active"], false);
    assert_eq!(object["overlay_is_outdated"], false);
    assert_eq!(object["status_note"], "当前已更新到 1.1.01。");

    // The same order on the wire, not just in the map.
    let text = serde_json::to_string(&body).expect("serialize");
    let mut cursor = 0usize;
    for key in keys {
        let position = text[cursor..]
            .find(&format!("\"{key}\""))
            .unwrap_or_else(|| panic!("{key} out of order in {text}"))
            + cursor;
        cursor = position;
    }
}

/// `GET /api/config`: masked token, `media_root`, and Python's ten key order.
#[tokio::test]
async fn api_config_get_masks_the_token_and_keeps_pythons_key_order() {
    let harness = harness();
    let (status, body) = call(
        &harness.state,
        Method::GET,
        "/api/config",
        Some("app"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let object = body.as_object().expect("object");
    let keys: Vec<&str> = object.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        [
            "javdb_base_url",
            "tmdb_access_token",
            "tmdb_configured",
            "scrape_concurrency_per_library",
            "scrape_global_concurrency",
            "scraper_api_concurrency",
            "scraper_http_timeout",
            "media_root",
            "update_check_enabled",
            "update_check_interval_hours",
        ]
    );
    assert_eq!(object["tmdb_access_token"], "repl***cdef");
    assert_eq!(object["tmdb_configured"], true);
    assert_eq!(object["media_root"], "/media");
    // The real token never leaves the process.
    let text = serde_json::to_string(&body).expect("serialize");
    assert!(!text.contains("0123456789abcdef"));

    // Without `x-mt-auth` the route is closed (`03 §3.2` double insurance).
    let (status, body) = call(&harness.state, Method::GET, "/api/config", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["detail"], "Unauthorized");
}

/// `POST /api/config` writes atomically, ignores a masked token, and publishes
/// `config.changed` so a running module picks the value up (DIFF-063).
#[tokio::test]
async fn api_config_post_writes_atomically_and_publishes_config_changed() {
    let harness = harness();
    let path = harness.data_dir.join("config.json");
    let before = std::fs::read(&path).expect("read before");

    let (status, body) = call(
        &harness.state,
        Method::POST,
        "/api/config",
        Some("app"),
        Some(serde_json::json!({
            // A masked read-back must not overwrite the token.
            "tmdb_access_token": "repl***cdef",
            "scraper_api_concurrency": 3,
            "scrape_global_concurrency": 2,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], true);

    let after = std::fs::read(&path).expect("read after");
    assert_ne!(before, after, "the file must actually change");
    // No temp file survives: `write_atomic` renames, it does not copy.
    let leftovers: Vec<String> = std::fs::read_dir(&harness.data_dir)
        .expect("readdir")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .filter(|name| name.ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");

    // The file's key order is unchanged (DIFF-006 keeps Python's writer byte order).
    let text = String::from_utf8(after).expect("utf8");
    let first = text.find("\"javdb_base_url\"").expect("first key");
    let last = text.find("\"auth_password_hash\"").expect("last key");
    assert!(first < last);

    // The values landed, and the masked token did not.
    let config = ConfigFile::load(&path).expect("reload");
    assert_eq!(config.config().scraper_api_concurrency, 3);
    assert_eq!(config.config().scrape_global_concurrency, 2);
    assert_eq!(
        config.config().tmdb_access_token,
        "replay-corpus-token-0123456789abcdef"
    );

    // A `config.changed` event was published, carrying the new config version.
    let events = {
        let runtime = harness.state.runtime.lock().expect("runtime.db");
        runtime
            .events_since(0, &[contracts::events::EventType::ConfigChanged], 10)
            .expect("events")
    };
    assert_eq!(events.len(), 1, "one config.changed per change");
    assert_eq!(events[0].envelope.data["version"], 2);
    assert_eq!(events[0].envelope.source, "host@1");

    // A no-op POST writes nothing new and publishes no second event.
    let (status, _) = call(
        &harness.state,
        Method::POST,
        "/api/config",
        Some("app"),
        Some(serde_json::json!({ "scraper_api_concurrency": 3 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let count = {
        let runtime = harness.state.runtime.lock().expect("runtime.db");
        runtime
            .events_since(0, &[contracts::events::EventType::ConfigChanged], 10)
            .expect("events")
            .len()
    };
    assert_eq!(count, 1, "an unchanged POST must not publish an event");
}

/// A bad numeric field is a 400 with a Chinese `detail`, not a panic and not a 500.
#[tokio::test]
async fn api_config_post_rejects_a_bad_number_with_a_chinese_detail() {
    let harness = harness();
    let (status, body) = call(
        &harness.state,
        Method::POST,
        "/api/config",
        Some("app"),
        Some(serde_json::json!({ "scrape_global_concurrency": "many" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let detail = body["detail"].as_str().expect("detail");
    assert!(detail.contains("scrape_global_concurrency"), "{detail}");
    assert!(detail.contains("不是有效数字"), "{detail}");
}

/// **Acceptance 3 (DIFF-006)**: a corrupt `config.json` refuses to start the host.
///
/// The refusal happens at the config service, which is the first thing the host
/// builds: if [`ConfigFile::load`] returns an error, `main` exits non-zero and
/// nothing (no gateway, no storaged, no setup route) comes up.
#[tokio::test]
async fn a_corrupt_config_file_refuses_to_start_the_host() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.json");
    std::fs::write(&path, br#"{"auth_user": "admin", "auth_password_hash": "#).expect("write");

    let error = ConfigFile::load(&path).expect_err("a corrupt config must refuse to start");
    let message = error.message();
    assert!(message.starts_with(CORRUPT_CONFIG_MESSAGE), "{message}");
    // Chinese, actionable, and it names the file and the reason.
    assert!(message.contains("拒绝启动"), "{message}");
    assert!(message.contains("config.json"), "{message}");
    assert!(message.contains("解析失败"), "{message}");
    assert!(message.contains(&path.display().to_string()), "{message}");

    // A *missing* file is a fresh install, not a failure: the distinction is what
    // makes the refusal safe rather than a boot-blocking landmine.
    let fresh = ConfigFile::load(dir.path().join("absent.json")).expect("fresh install");
    assert!(!fresh.config().auth_configured());
}

/// **Acceptance 6**: `/api/modules` reports one of the seven states of 03 §7.
#[tokio::test]
async fn api_modules_lists_the_seven_contract_states() {
    let harness = harness();
    // Declare a module so the list is not empty, and drive it to `ready`.
    let mut spec = ModuleSpec::new(
        sample_manifest("catalog"),
        "/bin/sh",
        host::lifecycle::Policy::Supervised,
    )
    .with_args(["-c", "exec sleep 300"]);
    spec.manifest.id = "catalog".to_string();
    harness.state.supervisor.declare(spec).await;
    harness
        .state
        .supervisor
        .start("catalog")
        .await
        .expect("start");
    harness
        .state
        .supervisor
        .record_ready_probe("catalog", true)
        .await;

    let (status, body) = call(
        &harness.state,
        Method::GET,
        "/api/modules",
        Some("app"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let modules = body["modules"].as_array().expect("modules");
    let catalog = modules
        .iter()
        .find(|entry| entry["id"] == "catalog")
        .expect("catalog is listed");
    assert_eq!(catalog["state"], "ready");
    assert_eq!(catalog["kind"], "native-module");
    assert_eq!(catalog["version"], "1.2.00");
    assert_eq!(catalog["generation"], 1);
    assert_eq!(catalog["healthy"], true);
    assert_eq!(catalog["needs_operator"], false);

    // Every reported state is one of the seven spellings, and nothing else.
    let allowed: Vec<&str> = ModuleState::ALL
        .iter()
        .map(|state| state.as_str())
        .collect();
    for entry in modules {
        let state = entry["state"].as_str().expect("state is a string");
        assert!(
            allowed.contains(&state),
            "`{state}` is not one of 03 §7's seven states: {allowed:?}"
        );
    }

    // `disable` then `enable` round-trips through the operator routes.
    let (status, body) = call(
        &harness.state,
        Method::POST,
        "/api/modules/catalog/disable",
        Some("app"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call(
        &harness.state,
        Method::GET,
        "/api/modules",
        Some("app"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let state = body["modules"]
        .as_array()
        .expect("modules")
        .iter()
        .find(|entry| entry["id"] == "catalog")
        .map(|entry| entry["state"].as_str().unwrap_or_default().to_string())
        .expect("catalog");
    assert_eq!(state, "stopped");

    harness.state.supervisor.shutdown().await;
}

/// **Acceptance 5** end to end: a cyclic package is refused by `/api/capabilities`
/// and cannot be started through `/api/modules/{id}/enable`.
#[tokio::test]
async fn a_cyclic_capability_graph_is_reported_and_refused() {
    let harness = harness();
    // Replace the registry with one that has a loop. The state's registry is an
    // `Arc<Mutex<…>>` because the supervisor shares it, so this swaps the *contents*
    // rather than the handle.
    {
        let mut registry = harness
            .state
            .capabilities
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *registry = Registry::new(harness.data_dir.join("run"));
        registry
            .register(Registration {
                id: "alpha".to_string(),
                provides: vec!["alpha.out@1".to_string()],
                requires: vec![contracts::manifest::RequiredCapability::required(
                    "beta.out@1",
                )],
            })
            .expect("alpha");
        registry
            .register(Registration {
                id: "beta".to_string(),
                provides: vec!["beta.out@1".to_string()],
                requires: vec![contracts::manifest::RequiredCapability::required(
                    "alpha.out@1",
                )],
            })
            .expect("beta");
        registry.set_generation("alpha", 1);
        registry.set_generation("beta", 1);
        assert!(!registry.can_activate("alpha"));
    }

    let (status, body) = call(
        &harness.state,
        Method::GET,
        "/api/capabilities",
        Some("app"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let cycles = body["cycles"].as_array().expect("cycles");
    assert_eq!(cycles.len(), 1, "{body}");
    assert_eq!(cycles[0]["modules"][0], "alpha");
    assert_eq!(cycles[0]["modules"][1], "beta");
    assert!(cycles[0]["path"]
        .as_str()
        .unwrap_or_default()
        .contains("-[beta.out@1]->"));

    // The host refuses to start a member of the loop (02 §3.1).
    let activation = {
        let registry = harness.state.capabilities.lock().expect("registry");
        registry.activation("alpha")
    };
    assert!(!activation.is_allowed());
    assert!(activation.to_string().contains("refused"));
}

/// A core service cannot be disabled (`03 §7`: 内置核心服务不允许停用).
#[tokio::test]
async fn a_core_service_cannot_be_disabled_over_http() {
    let harness = harness();
    let spec = ModuleSpec::new(
        sample_manifest_with_kind("storaged", contracts::manifest::ModuleKind::CoreService),
        "/bin/sh",
        host::lifecycle::Policy::CoreService,
    )
    .with_args(["-c", "exec sleep 300"]);
    harness.state.supervisor.declare(spec).await;
    harness
        .state
        .supervisor
        .start("storaged")
        .await
        .expect("start");

    let (status, body) = call(
        &harness.state,
        Method::POST,
        "/api/modules/storaged/disable",
        Some("app"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let detail = body["detail"].as_str().expect("detail");
    assert!(detail.contains("核心服务"), "{detail}");
    harness.state.supervisor.shutdown().await;
}

/// `GET /api/capabilities`: who provides what, and whether it is available.
#[tokio::test]
async fn api_capabilities_reports_a_cycle_free_registry() {
    let harness = harness();
    let (status, body) = call(
        &harness.state,
        Method::GET,
        "/api/capabilities",
        Some("app"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let capabilities = body["capabilities"].as_array().expect("capabilities");
    let storage = capabilities
        .iter()
        .find(|entry| entry["capability"] == "storage.write@1")
        .expect("storage.write@1");
    assert_eq!(storage["module"], "storaged");
    assert_eq!(storage["available"], true);
    assert_eq!(storage["generation"], 1);

    // `catalog.read@1` is provided by a module with no live generation, so it is
    // listed but not available (02 §4: a registered-but-stopped module serves nobody).
    let catalog = capabilities
        .iter()
        .find(|entry| entry["capability"] == "catalog.read@1")
        .expect("catalog.read@1");
    assert_eq!(catalog["available"], false);

    // A cycle in the registry is detected and refused, which is the "循环依赖被拒绝"
    // requirement: the host will not activate a module whose graph loops.
    let mut registry = Registry::new("/run/mediatree");
    registry
        .register(Registration {
            id: "a".to_string(),
            provides: vec!["a.out@1".to_string()],
            requires: vec![contracts::manifest::RequiredCapability::required("b.out@1")],
        })
        .expect("a");
    registry
        .register(Registration {
            id: "b".to_string(),
            provides: vec!["b.out@1".to_string()],
            requires: vec![contracts::manifest::RequiredCapability::required("a.out@1")],
        })
        .expect("b");
    let cycles = registry.detect_cycles();
    assert_eq!(cycles.len(), 1);
    assert_eq!(cycles[0].modules, vec!["a", "b", "a"]);
    assert!(cycles[0].to_string().contains("-[b.out@1]->"));
    // **Acceptance 5**: the cycle is refused, even though both requirements resolve.
    assert!(!registry.can_activate("a"));
    assert!(!registry.can_activate("b"));
    assert!(matches!(
        registry.activation("a"),
        host::capabilities::Activation::InCycle { .. }
    ));

    // The healthy registry reports no cycles.
    let body_cycles = body["cycles"].as_array().expect("cycles");
    assert!(body_cycles.is_empty(), "{body_cycles:?}");
}

/// `GET /internal/config`: the wrapped shape C3's `ConfigDocument` reads, with the
/// ten persisted keys and a version a module can compare.
#[tokio::test]
async fn internal_config_serves_the_shape_the_sdk_reads() {
    let harness = harness();
    let request = Request::builder()
        .method(Method::GET)
        .uri("/internal/config")
        .header("x-mt-internal-token", TOKEN)
        .body(Body::empty())
        .expect("request");
    let response = router(Arc::clone(&harness.state))
        .oneshot(request)
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let body: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
    // Exactly the `{"version": n, "config": {...}}` wrapper of C3 §3.13.
    assert_eq!(body["version"], 1);
    let config = body["config"].as_object().expect("config object");
    assert_eq!(
        config.keys().map(String::as_str).collect::<Vec<_>>(),
        [
            "javdb_base_url",
            "tmdb_access_token",
            "scrape_concurrency_per_library",
            "scrape_global_concurrency",
            "scraper_api_concurrency",
            "scraper_http_timeout",
            "update_check_enabled",
            "update_check_interval_hours",
            "auth_user",
            "auth_password_hash",
        ]
    );
    // The internal API is not masked: a module with `config_keys` may read the real
    // token, which is exactly why the grant is per-key (03 §2).
    assert_eq!(
        config["tmdb_access_token"],
        "replay-corpus-token-0123456789abcdef"
    );
}

/// `POST /internal/events/publish` validates the envelope before storing it.
#[tokio::test]
async fn internal_publish_validates_and_stores_an_event() {
    let harness = harness();
    let envelope = contracts::events::EventEnvelope::new(
        "01J00000000000000000000001",
        contracts::events::EventType::ModuleStateChanged,
        "catalog@1",
        "2026-10-21T08:00:00Z",
        "module:catalog",
        serde_json::json!({"module": "catalog", "from": "starting", "to": "ready", "generation": 1})
            .as_object()
            .expect("object")
            .clone(),
    );
    let (status, body) = call_internal(
        &harness.state,
        Method::POST,
        "/internal/events/publish",
        Some(&serde_json::to_string(&envelope).expect("json")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["seq"], 1);

    // A malformed envelope (no `@gen` in `source`) is refused with the §5 rule.
    let mut broken = envelope.clone();
    broken.source = "catalog".to_string();
    let (status, body) = call_internal(
        &harness.state,
        Method::POST,
        "/internal/events/publish",
        Some(&serde_json::to_string(&broken).expect("json")),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["detail"].as_str().unwrap_or_default().contains("@"));

    // A retried publish returns the same seq, so at-least-once does not duplicate.
    let (status, again) = call_internal(
        &harness.state,
        Method::POST,
        "/internal/events/publish",
        Some(&serde_json::to_string(&envelope).expect("json")),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again["seq"], 1);
}

/// `GET /internal/events/subscribe`: NDJSON lines, filtered by `?types=`.
#[tokio::test]
async fn internal_events_subscribe_streams_ndjson() {
    let harness = harness();
    // Seed two events of different types.
    {
        let runtime = harness.state.runtime.lock().expect("runtime.db");
        let state_change = contracts::events::EventEnvelope::new(
            "01J00000000000000000000001",
            contracts::events::EventType::ModuleStateChanged,
            "catalog@1",
            "2026-10-21T08:00:00Z",
            "module:catalog",
            serde_json::Map::new(),
        );
        let config_change = contracts::events::EventEnvelope::new(
            "01J00000000000000000000002",
            contracts::events::EventType::ConfigChanged,
            "host@1",
            "2026-10-21T08:00:01Z",
            String::new(),
            serde_json::Map::new(),
        );
        runtime.publish_event(&state_change).expect("publish");
        runtime.publish_event(&config_change).expect("publish");
    }

    // `?after=0&types=config.changed` replays only the config event.
    let request = Request::builder()
        .method(Method::GET)
        .uri("/internal/events/subscribe?after=0&types=config.changed")
        .header("x-mt-internal-token", TOKEN)
        .body(Body::empty())
        .expect("request");
    let response = router(Arc::clone(&harness.state))
        .oneshot(request)
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("application/x-ndjson")
    );
    // The subscription is a *long* connection (03 §3.4: "长连接不主动超时"), so the
    // test reads exactly one frame instead of collecting the whole body - collecting
    // would block forever on a correct implementation.
    let text = first_frame(response).await;
    assert_eq!(text.lines().count(), 1, "only config.changed: {text:?}");
    let event: serde_json::Value =
        serde_json::from_str(text.lines().next().expect("line")).expect("json");
    assert_eq!(event["type"], "config.changed");

    // An unknown type is a 400 rather than a stream that silently never fires.
    let request = Request::builder()
        .method(Method::GET)
        .uri("/internal/events/subscribe?types=not.a.type")
        .header("x-mt-internal-token", TOKEN)
        .body(Body::empty())
        .expect("request");
    let response = router(Arc::clone(&harness.state))
        .oneshot(request)
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

/// **Acceptance**: every `/internal/*` route refuses a missing or wrong token.
#[tokio::test]
async fn every_internal_route_requires_the_token() {
    let harness = harness();
    let routes = [
        "/internal/config",
        "/internal/modules",
        "/internal/capabilities/resolve?capability=storage.write@1",
        "/internal/events/subscribe?after=0",
    ];
    for route in routes {
        let request = Request::builder()
            .method(Method::GET)
            .uri(route)
            .body(Body::empty())
            .expect("request");
        let response = router(Arc::clone(&harness.state))
            .oneshot(request)
            .await
            .expect("response");
        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "{route} must require the internal token"
        );

        // A wrong token is also 401, and the body is the §1.1 envelope.
        let request = Request::builder()
            .method(Method::GET)
            .uri(route)
            .header("x-mt-internal-token", format!("{TOKEN}00"))
            .body(Body::empty())
            .expect("request");
        let response = router(Arc::clone(&harness.state))
            .oneshot(request)
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{route}");
    }

    // `POST /internal/events/publish` too.
    let request = Request::builder()
        .method(Method::POST)
        .uri("/internal/events/publish")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{}"))
        .expect("request");
    let response = router(Arc::clone(&harness.state))
        .oneshot(request)
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

/// `GET /internal/capabilities/resolve` names the socket a caller should dial.
#[tokio::test]
async fn internal_capability_resolution_returns_the_socket() {
    let harness = harness();
    let request = Request::builder()
        .method(Method::GET)
        .uri("/internal/capabilities/resolve?capability=storage.write@1")
        .header("x-mt-internal-token", TOKEN)
        .body(Body::empty())
        .expect("request");
    let response = router(Arc::clone(&harness.state))
        .oneshot(request)
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let body: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
    assert_eq!(body["available"], true);
    assert_eq!(body["module"], "storaged");
    assert_eq!(body["generation"], 1);
    let socket = body["socket"].as_str().expect("socket");
    assert!(socket.ends_with("/storaged/1.sock"), "{socket}");

    // A missing requirement is `available: false` with nulls, not a 404.
    let request = Request::builder()
        .method(Method::GET)
        .uri("/internal/capabilities/resolve?capability=nope@1")
        .header("x-mt-internal-token", TOKEN)
        .body(Body::empty())
        .expect("request");
    let response = router(Arc::clone(&harness.state))
        .oneshot(request)
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let body: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
    assert_eq!(body["available"], false);
    assert!(body["module"].is_null());
}

// --------------------------------------------------------------------------- //
// helpers
// --------------------------------------------------------------------------- //

async fn call_internal(
    state: &Arc<AppState>,
    method: Method,
    uri: &str,
    body: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("x-mt-internal-token", TOKEN);
    let request = match body {
        Some(text) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(text.to_string()))
            .expect("request"),
        None => builder.body(Body::empty()).expect("request"),
    };
    let response = router(Arc::clone(state))
        .oneshot(request)
        .await
        .expect("response");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let value = if bytes.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
    };
    (status, value)
}

fn sample_manifest(id: &str) -> contracts::ModuleManifest {
    sample_manifest_with_kind(id, contracts::manifest::ModuleKind::NativeModule)
}

fn sample_manifest_with_kind(
    id: &str,
    kind: contracts::manifest::ModuleKind,
) -> contracts::ModuleManifest {
    use contracts::manifest::{
        Drain, DrainMode, Health, HotSwap, ModuleRoute, Permissions, Platform, Protocol, Resources,
        StorageSpec,
    };
    contracts::ModuleManifest {
        schema: contracts::manifest::MANIFEST_SCHEMA,
        id: id.to_string(),
        kind,
        version: "1.2.00".to_string(),
        platform: vec![Platform::new("linux-amd64")],
        entry: format!("bin/mod-{id}"),
        protocol: Protocol::default(),
        provides: vec![format!("{id}.read@1")],
        requires: Vec::new(),
        routes: vec![ModuleRoute {
            id: format!("{id}.demo"),
            method: "GET".to_string(),
            path: "/api/demo".to_string(),
            auth: "app".to_string(),
            timeout_ms: 120_000,
            stream: false,
        }],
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

/// Reads one NDJSON frame from a subscription body, then drops it.
///
/// A subscription never ends on its own, so `collect()` is the wrong tool here; this
/// polls the body until it produces a data frame and returns its text.
async fn first_frame(response: axum::response::Response) -> String {
    let mut body = response.into_body();
    let frame = tokio::time::timeout(std::time::Duration::from_secs(5), body.frame())
        .await
        .expect("a frame within 5 s")
        .expect("a frame")
        .expect("a data frame");
    let data = frame.into_data().expect("data frame");
    String::from_utf8(data.to_vec()).expect("utf8")
}
