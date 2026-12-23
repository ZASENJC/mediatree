//! CCR-009 §3: who may write configuration, and what everyone learns about it.

mod support;

use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;

use axum::http::{Method, StatusCode};
use host::config::{Config, ConfigFile};
use serde_json::{json, Value};
use support::{manifest, Harness, TMDB_TOKEN};

const GET: Method = Method::GET;
const POST: Method = Method::POST;
/// `mt_auth::password::hash_password_with("long-enough", &[7; 16])`.
const HASH: &str = "pbkdf2:07070707070707070707070707070707:cdb5725de70a8475bdb616a873e3c100cd3d72e72b97bb8ff3f4aa285fd3854b";
const CREDENTIALS: &str = "/internal/config/credentials";
const IMAGE_HOSTS: &str = "plugin_image_hosts";

async fn view(harness: &Harness) -> Value {
    let uri = "/internal/config";
    harness.internal("gateway", GET, uri, None).await.1
}

fn account(mode: &str, revision: u64, name: &str) -> Option<Value> {
    Some(json!({
        "mode": mode, "expected_revision": revision,
        "auth_user": name, "auth_password_hash": HASH,
    }))
}

#[tokio::test]
async fn setup_succeeds_exactly_once() {
    let harness = Harness::with(|_| {}).await;
    harness.run_gateway().await;
    let fresh = view(&harness).await;
    assert_eq!(fresh["auth_state"], "setup");
    assert_eq!(fresh["first_setup_pending"], true);
    let revision = fresh["revision"].as_u64().expect("revision");

    let attempt = |name| {
        harness.internal(
            "gateway",
            POST,
            CREDENTIALS,
            account("setup", revision, name),
        )
    };
    let (one, two) = tokio::join!(attempt("one"), attempt("two"));
    let mut answers = [one, two];
    answers.sort_by_key(|(status, _)| status.as_u16());
    assert_eq!(answers[0].0, StatusCode::OK, "{}", answers[0].1);
    assert_eq!(answers[0].1["revision"], revision + 1);
    assert_eq!(answers[1].0, StatusCode::CONFLICT);

    let after = view(&harness).await;
    assert_eq!(after["auth_state"], "configured");
    assert_eq!(after["first_setup_pending"], false);
    assert_eq!(after["revision"], revision + 1);
    let saved = ConfigFile::load(harness.data_dir.join("config.json")).expect("reload");
    assert_eq!(saved.config().auth_password_hash, HASH);
    harness.state.supervisor.shutdown().await;
}

#[tokio::test]
async fn an_account_change_needs_the_current_revision_and_the_gateway() {
    let harness = Harness::new().await;
    harness.run_gateway().await;
    harness
        .run(manifest("catalog", "native-module", |_| {}))
        .await;
    let post = |module, body| harness.internal(module, POST, CREDENTIALS, body);

    let (status, body) = post("gateway", account("change", 9, "new")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "revision_conflict");
    let (status, body) = post("gateway", account("setup", 1, "new")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "already_configured");
    let (status, _) = post("catalog", account("change", 1, "new")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let mut plaintext = account("change", 1, "new").expect("body");
    plaintext["auth_password_hash"] = json!("plain-secret");
    let (status, body) = post("gateway", Some(plaintext)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(!body.to_string().contains("plain-secret"));

    let (status, body) = post("gateway", account("change", 1, "new")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let saved = ConfigFile::load(harness.data_dir.join("config.json")).expect("reload");
    assert_eq!(saved.config().auth_user, "new");
    assert_eq!(saved.config().tmdb_access_token, TMDB_TOKEN, "kept");
    harness.state.supervisor.shutdown().await;
}

#[tokio::test]
async fn only_catalog_and_metadata_may_store_the_tmdb_token() {
    let harness = Harness::new().await;
    harness.run_gateway().await;
    harness
        .run(manifest("metadata", "native-module", |document| {
            document["config_keys"] = json!(["tmdb_access_token"]);
        }))
        .await;
    let uri = "/internal/config/tmdb-token";
    let body = || Some(json!({ "tmdb_access_token": "fresh-token" }));
    let (status, _) = harness.internal("gateway", POST, uri, body()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, answer) = harness.internal("metadata", POST, uri, body()).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let uri = "/internal/config";
    let (_, seen) = harness.internal("metadata", GET, uri, None).await;
    assert_eq!(
        seen["config"],
        json!({ "tmdb_access_token": "fresh-token" })
    );
    harness.state.supervisor.shutdown().await;
}

/// A request that fails half-way must not leave its first half behind.
#[tokio::test]
async fn a_refused_settings_change_changes_nothing() {
    let harness = Harness::new().await;
    let uri = "/api/config";
    let body = json!({ "scraper_api_concurrency": 3, "scrape_global_concurrency": "many" });
    let (status, _) = harness.public(POST, uri, Some("app"), Some(body)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = harness
        .public(POST, uri, Some("app"), Some(json!([])))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    // The first of two headers counts; the harness adds `application/json` after this one.
    let request = axum::http::Request::post(uri)
        .header("x-mt-internal-token", harness.token("host", 1))
        .header("x-mt-auth", "app")
        .header("content-type", "text/plain");
    let body = json!({ "scraper_api_concurrency": 3 });
    let (status, _) = harness.send(request, Some(body)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let config = harness.state.config.lock().expect("config");
    let default = Config::default().scraper_api_concurrency;
    assert_eq!(config.config().scraper_api_concurrency, default);
    assert_eq!(config.revision(), 1);
}

/// CCR-009 §3.3: computed, so neither the file nor the revision changes.
#[tokio::test]
async fn image_hosts_follow_the_plugins_in_use() {
    let harness = Harness::new().await;
    for (id, keys) in [("metadata", json!([])), ("artwork", json!([IMAGE_HOSTS]))] {
        let edit = |document: &mut Value| document["config_keys"] = keys;
        harness.run(manifest(id, "native-module", edit)).await;
    }
    let runner = harness.data_dir.join("app/bin/mt-plugin-runner");
    let plugin = harness.data_dir.join("plugins/extra/1.0.0");
    for directory in [runner.parent().expect("bin"), &plugin] {
        std::fs::create_dir_all(directory).expect("mkdir");
    }
    std::fs::write(&runner, "#!/bin/sh\nexec sleep 300\n").expect("write");
    std::fs::set_permissions(&runner, Permissions::from_mode(0o755)).expect("chmod");
    let document = json!({ "id": "extra", "entry": "extra.wasm",
                           "permissions": { "net": ["covers.example"] } });
    std::fs::write(plugin.join("plugin.json"), document.to_string()).expect("write");
    std::fs::write(plugin.join("extra.wasm"), "").expect("write");

    for (verb, hosts) in [
        ("refresh", json!([])),
        ("enable", json!(["covers.example"])),
        ("disable", json!([])),
    ] {
        let uri = format!("/internal/plugins/extra/{verb}");
        let (status, answer) = harness.internal("metadata", POST, &uri, None).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        let read = harness.internal("artwork", GET, "/internal/config", None);
        let seen = read.await.1;
        assert_eq!(seen["config"], json!({ IMAGE_HOSTS: hosts }), "{verb}");
        assert_eq!(seen["revision"], 1);
    }
    harness.state.supervisor.shutdown().await;
}
