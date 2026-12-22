//! The host's HTTP contract, driven through the real router without a socket.

mod support;

use axum::http::{Method, StatusCode};
use host::capabilities::{Registration, Registry};
use host::config::{ConfigFile, CORRUPT_CONFIG_MESSAGE};
use host::lifecycle::ModuleState;
use serde_json::json;
use support::{manifest, Harness};

const GET: Method = Method::GET;
const POST: Method = Method::POST;

/// **Acceptance 4**: `/api/version`'s eight keys, in B9 Q5's order, spelled exactly.
#[tokio::test]
async fn api_version_returns_the_eight_keys_in_b9_order() {
    let harness = Harness::new().await;
    // Public: no `x-mt-auth` header at all, which is what `security.py:39` means.
    let (status, body) = harness.public(GET, "/api/version", None, None).await;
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
    let harness = Harness::new().await;
    let (status, body) = harness.public(GET, "/api/config", Some("app"), None).await;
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
    let (status, body) = harness.public(GET, "/api/config", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["detail"], "Unauthorized");
}

/// `POST /api/config` writes atomically, ignores a masked token, and publishes
/// `config.changed` so a running module picks the value up (DIFF-063).
#[tokio::test]
async fn api_config_post_writes_atomically_and_publishes_config_changed() {
    let harness = Harness::new().await;
    let path = harness.data_dir.join("config.json");
    let before = std::fs::read(&path).expect("read before");

    let (status, body) = harness
        .public(
            POST,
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
    let (status, _) = harness
        .public(
            POST,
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
    let harness = Harness::new().await;
    let (status, body) = harness
        .public(
            POST,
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

#[tokio::test]
async fn api_modules_lists_states_and_takes_commands() {
    let harness = Harness::new().await;
    harness
        .run(manifest("catalog", "native-module", |_| {}))
        .await;

    let (status, body) = harness.public(GET, "/api/modules", Some("app"), None).await;
    assert_eq!(status, StatusCode::OK);
    let catalog = &body["modules"][0];
    assert_eq!(catalog["id"], "catalog");
    assert_eq!(catalog["kind"], "native-module");
    assert_eq!(catalog["version"], "1.2.00");
    assert_eq!(catalog["generation"], 1);
    assert_eq!(catalog["state"], "ready");
    assert_eq!(catalog["healthy"], true);
    assert_eq!(catalog["needs_operator"], false);

    let disable = "/api/modules/catalog/disable";
    let (status, body) = harness.public(POST, disable, Some("app"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, body) = harness.public(GET, "/api/modules", Some("app"), None).await;
    assert_eq!(body["modules"][0]["state"], "stopped");

    let missing = "/api/modules/nope/restart";
    let (status, _) = harness.public(POST, missing, Some("app"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    harness.state.supervisor.shutdown().await;
}

#[tokio::test]
async fn a_core_service_cannot_be_disabled() {
    let harness = Harness::new().await;
    harness.run_gateway().await;
    let uri = "/api/modules/gateway/disable";
    let (status, body) = harness.public(POST, uri, Some("app"), None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "core_service");
    assert!(body["detail"]
        .as_str()
        .expect("detail")
        .contains("核心服务"));
    harness.state.supervisor.shutdown().await;
}

#[tokio::test]
async fn api_capabilities_reports_availability_and_cycles() {
    let harness = Harness::new().await;
    let requires = |cap: &str| vec![contracts::manifest::RequiredCapability::required(cap)];
    {
        let mut registry = harness.state.capabilities.lock().expect("registry");
        for (id, provides, needs) in [
            ("alpha", "alpha.out@1", requires("beta.out@1")),
            ("beta", "beta.out@1", requires("alpha.out@1")),
        ] {
            registry
                .register(Registration {
                    id: id.to_string(),
                    provides: vec![provides.to_string()],
                    requires: needs,
                })
                .expect("register");
        }
        registry.set_generation("alpha", 1);
        assert!(!registry.can_activate("alpha"));
    }
    let uri = "/api/capabilities";
    let (status, body) = harness.public(GET, uri, Some("app"), None).await;
    assert_eq!(status, StatusCode::OK);
    let available = |name: &str| {
        body["capabilities"]
            .as_array()
            .expect("list")
            .iter()
            .find(|entry| entry["capability"] == name)
            .map(|entry| (entry["module"].clone(), entry["available"].clone()))
    };
    assert_eq!(
        available("alpha.out@1"),
        Some((json!("alpha"), json!(true)))
    );
    assert_eq!(available("beta.out@1"), Some((json!("beta"), json!(false))));
    assert_eq!(available("tasks@1"), Some((json!("host"), json!(true))));
    assert_eq!(
        body["cycles"][0]["modules"],
        json!(["alpha", "beta", "alpha"])
    );
}

#[test]
fn an_empty_registry_has_no_cycles() {
    assert!(Registry::new("/run/mediatree").detect_cycles().is_empty());
    assert_eq!(ModuleState::ALL.len(), 7, "03 §7 names seven states");
}
