//! CCR-009 §1: who may call the host, and what each caller gets back.

mod support;

use axum::http::{Method, Request, StatusCode};
use serde_json::json;
use support::{manifest, Harness, TMDB_TOKEN};

const GET: Method = Method::GET;
const POST: Method = Method::POST;

async fn harness() -> Harness {
    let harness = Harness::new().await;
    harness.run_gateway().await;
    harness
        .run(manifest("catalog", "native-module", |document| {
            document["requires"] = json!([{ "cap": "media.probe@1" }, { "cap": "tasks@1" }]);
            document["config_keys"] = json!(["javdb_base_url", "scraper_http_timeout"]);
        }))
        .await;
    harness
        .run(manifest("media-probe", "native-module", |document| {
            document["provides"] = json!(["media.probe@1"]);
        }))
        .await;
    harness
}

#[tokio::test]
async fn internal_routes_need_a_token_that_matches_the_claimed_identity() {
    let harness = harness().await;
    let uri = "/internal/modules";
    let anonymous = Request::builder().uri(uri);
    let (status, body) = harness.send(anonymous, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "unauthorized");

    let borrowed = Request::builder()
        .uri(uri)
        .header("x-mt-module", "catalog@1")
        .header("x-mt-internal-token", harness.token("media-probe", 1));
    assert_eq!(
        harness.send(borrowed, None).await.0,
        StatusCode::UNAUTHORIZED
    );

    let (status, _) = harness.internal("catalog", GET, uri, None).await;
    assert_eq!(status, StatusCode::OK);
    harness.state.supervisor.shutdown().await;
}

#[tokio::test]
async fn an_old_generation_is_refused_after_a_restart() {
    let harness = harness().await;
    let supervisor = &harness.state.supervisor;
    supervisor
        .apply_command(host::Command::Restart {
            module: "catalog".to_string(),
        })
        .await
        .expect("restart");
    let (status, body) = harness
        .internal("catalog", GET, "/internal/modules", None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "stale_generation");
    let current = harness.signed("catalog", 2, GET, "/internal/modules");
    assert_eq!(harness.send(current, None).await.0, StatusCode::OK);
    supervisor.shutdown().await;
}

#[tokio::test]
async fn a_capability_is_resolved_only_for_callers_that_declare_it() {
    let harness = harness().await;
    let uri = "/internal/capabilities/resolve?capability=media.probe@1";
    let (status, body) = harness.internal("catalog", GET, uri, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["available"], true);
    assert_eq!(body["module"], "media-probe");
    assert_eq!(body["generation"], 1);
    assert_eq!(body["token"], harness.token("media-probe", 1));
    let socket = body["socket"].as_str().expect("socket");
    assert!(socket.ends_with("/media-probe/1.sock"), "{socket}");

    let (status, body) = harness.internal("media-probe", GET, uri, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "capability_not_declared");

    // The host checks its callers' own identity, so its token is never handed out.
    let host = "/internal/capabilities/resolve?capability=tasks@1";
    let (_, body) = harness.internal("catalog", GET, host, None).await;
    assert_eq!(body["available"], true);
    assert_eq!(body["token"], json!(null));

    let stop = host::Command::Disable {
        module: "media-probe".to_string(),
    };
    let supervisor = &harness.state.supervisor;
    supervisor.apply_command(stop).await.expect("disable");
    let (status, body) = harness.internal("catalog", GET, uri, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["available"], false);
    assert_eq!(body["socket"], json!(null));
    assert_eq!(body["token"], json!(null));
    supervisor.shutdown().await;
}

#[tokio::test]
async fn configuration_is_cut_down_to_the_callers_manifest() {
    let harness = harness().await;
    let uri = "/internal/config";
    let (status, body) = harness.internal("catalog", GET, uri, None).await;
    assert_eq!(status, StatusCode::OK);
    let keys: Vec<&String> = body["config"].as_object().expect("config").keys().collect();
    assert_eq!(keys, ["javdb_base_url", "scraper_http_timeout"]);
    let (_, body) = harness.internal("media-probe", GET, uri, None).await;
    assert_eq!(body["config"], json!({}));
    assert!(!body.to_string().contains(TMDB_TOKEN));
    harness.state.supervisor.shutdown().await;
}

/// The level in `x-mt-auth` counts only when the gateway vouches for it.
#[tokio::test]
async fn public_routes_accept_only_the_gateway() {
    let harness = harness().await;
    let disable = "/api/modules/catalog/disable";
    let bare = Request::builder()
        .method(POST)
        .uri(disable)
        .header("x-mt-auth", "app");
    assert_eq!(harness.send(bare, None).await.0, StatusCode::UNAUTHORIZED);

    let from_module = harness
        .signed("media-probe", 1, POST, disable)
        .header("x-mt-auth", "app");
    let (status, body) = harness.send(from_module, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "caller_not_allowed");

    for level in ["public", "media", "nonsense"] {
        let (status, body) = harness.public(POST, disable, Some(level), None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{level}");
        assert_eq!(body["detail"], "Unauthorized");
    }
    assert!(harness
        .state
        .supervisor
        .process_pid("catalog")
        .await
        .is_some());

    // Both spellings of "this is the gateway" work.
    let own_identity = harness
        .signed("gateway", 1, GET, "/api/modules")
        .header("x-mt-auth", "app");
    assert_eq!(harness.send(own_identity, None).await.0, StatusCode::OK);
    let (status, _) = harness.public(GET, "/api/modules", Some("app"), None).await;
    assert_eq!(status, StatusCode::OK);
    harness.state.supervisor.shutdown().await;
}

#[tokio::test]
async fn events_must_name_their_publisher() {
    let harness = harness().await;
    let event = |source: &str| {
        json!({
            "id": host::ids::ulid(), "type": "library.settings_changed", "version": 1,
            "source": source, "ts": host::ids::now_iso(), "key": "library:/media/a", "data": {}
        })
    };
    let uri = "/internal/events/publish";
    let forged = Some(event("scan@1"));
    let (status, body) = harness.internal("catalog", POST, uri, forged).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "source_mismatch");
    let own = event("catalog@1");
    let (status, first) = harness
        .internal("catalog", POST, uri, Some(own.clone()))
        .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let (_, again) = harness.internal("catalog", POST, uri, Some(own)).await;
    assert_eq!(
        first["seq"], again["seq"],
        "a retried publish is not a new event"
    );
    harness.state.supervisor.shutdown().await;
}

#[tokio::test]
async fn only_metadata_controls_plugins() {
    let harness = Harness::new().await;
    for id in ["metadata", "catalog"] {
        harness.run(manifest(id, "native-module", |_| {})).await;
    }
    let list = "/internal/plugins";
    let (status, body) = harness.internal("metadata", Method::GET, list, None).await;
    assert_eq!((status, body), (StatusCode::OK, json!({ "plugins": [] })));
    let (status, _) = harness.internal("catalog", Method::GET, list, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let enable = "/internal/plugins/absent/enable";
    let (status, body) = harness
        .internal("metadata", Method::POST, enable, None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], "plugin_not_found");
    harness.state.supervisor.shutdown().await;
}
