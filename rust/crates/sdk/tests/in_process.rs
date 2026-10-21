//! **Acceptance 1a · in-process runner** (07-workstreams.md, card C3).
//!
//! Every case here drives the module through [`sdk::Sdk::mount`], i.e. the same
//! `tower::Service` a host would call with `oneshot` — no socket, no hyper, no
//! gateway. That is the ADR optimisation #5 property: a module is testable without
//! the orchestration.
//!
//! This suite covers the transport-independent acceptance criteria (2, 3, 4 and the
//! route-table rule); `uds.rs` re-runs the important ones over a real Unix socket to
//! prove the two modes agree.

mod support;

use axum::http::{Method, StatusCode};
use sdk::Auth;
use support::*;

// --------------------------------------------------------------------------- //
// Acceptance 2 · internal token
// --------------------------------------------------------------------------- //

/// 03 §3.2: "SDK 中间件会拒绝没有这个头、或令牌不匹配的请求".
#[tokio::test]
async fn a_request_with_no_internal_token_is_rejected() {
    let sdk = sdk(None);
    let mounted = sdk.mount();
    let response = oneshot(
        &mounted,
        request_with(Method::GET, "/api/demo/ping", None, None),
    )
    .await;
    let (status, body) = status_and_body(response).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "no token must be rejected"
    );
    assert_eq!(
        body, r#"{"detail":"Unauthorized"}"#,
        "the envelope must be FastAPI's, byte for byte (03 section 1.1)"
    );
}

/// A syntactically valid token that is not the one the module was started with.
#[tokio::test]
async fn a_request_with_a_wrong_internal_token_is_rejected() {
    let sdk = sdk(None);
    let mounted = sdk.mount();
    let response = oneshot(
        &mounted,
        request_with(Method::GET, "/api/demo/ping", None, Some(WRONG_TOKEN)),
    )
    .await;
    let (status, body) = status_and_body(response).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body, r#"{"detail":"Unauthorized"}"#);
}

/// The same refusal applies to `/internal/*`: a module that answered
/// `/internal/drain` to anyone could be drained from inside the container.
#[tokio::test]
async fn the_internal_endpoints_also_require_the_token() {
    let sdk = sdk(None);
    let mounted = sdk.mount();
    for (method, path) in INTERNAL_ENDPOINTS {
        let verb = Method::from_bytes(method.as_bytes()).expect("a valid method");
        let response = oneshot(
            &mounted,
            request_with(verb.clone(), path, None, Some(WRONG_TOKEN)),
        )
        .await;
        let (status, body) = status_and_body(response).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{method} {path} must require the token: {body}"
        );
        assert_eq!(body, r#"{"detail":"Unauthorized"}"#, "{method} {path}");

        let response = oneshot(&mounted, request_with(verb, path, None, None)).await;
        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "{method} {path} without a token"
        );
    }
}

/// 03 §3.2: the positive half — the right token passes.
#[tokio::test]
async fn a_request_with_the_right_token_passes() {
    let sdk = sdk(None);
    let mounted = sdk.mount();
    let response = oneshot(
        &mounted,
        request_with(
            Method::GET,
            "/api/demo/ping",
            Some(Auth::Public),
            Some(TOKEN),
        ),
    )
    .await;
    let body = json_body(response).await;
    assert_eq!(body["pong"], true, "{body}");
}

// --------------------------------------------------------------------------- //
// Acceptance 3 · X-MT-Auth double insurance
// --------------------------------------------------------------------------- //

/// 03 §3.2: "必须检查 `X-MT-Auth` 是否满足该路由在清单中声明的级别（双重保险）".
///
/// The headline case from the task card: the manifest declares `app`, the request
/// asserts `public` -> rejected.
#[tokio::test]
async fn a_public_assertion_on_an_app_route_is_rejected() {
    let sdk = sdk(None);
    let mounted = sdk.mount();
    let response = oneshot(
        &mounted,
        request_with(
            Method::GET,
            "/api/demo/items",
            Some(Auth::Public),
            Some(TOKEN),
        ),
    )
    .await;
    let (status, body) = status_and_body(response).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "declared `app` but asserted `public` must be refused: {body}"
    );
    assert_eq!(body, r#"{"detail":"Unauthorized"}"#);

    // The same route with `app` passes, so the rejection is about the level and not
    // about the route being broken.
    let response = oneshot(
        &mounted,
        request_with(Method::GET, "/api/demo/items", Some(Auth::App), Some(TOKEN)),
    )
    .await;
    let body = json_body(response).await;
    assert_eq!(body["items"][0]["name"], "alpha", "{body}");
}

/// `media` does not satisfy `app` (03 §3.2: the levels are not a lattice), and a
/// missing `X-MT-Auth` fails a non-public route.
#[tokio::test]
async fn the_auth_level_matrix_is_enforced_per_route() {
    let sdk = sdk(None);
    let mounted = sdk.mount();

    // `app` route: neither `media`, nor `download`, nor an absent header is enough.
    for asserted in [Some(Auth::Media), Some(Auth::Download), None] {
        let response = oneshot(
            &mounted,
            request_with(Method::GET, "/api/demo/items", asserted, Some(TOKEN)),
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "GET /api/demo/items with {asserted:?} must be refused"
        );
    }

    // `media` route: `media` and `app` both pass.
    for asserted in [Some(Auth::Media), Some(Auth::App)] {
        let response = oneshot(
            &mounted,
            request_with(Method::GET, "/api/demo/stream/1", asserted, Some(TOKEN)),
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "GET /api/demo/stream/1 with {asserted:?} must be served"
        );
    }
    // `media` route: `public` and `download` are not enough.
    for asserted in [Some(Auth::Public), Some(Auth::Download), None] {
        let response = oneshot(
            &mounted,
            request_with(Method::GET, "/api/demo/stream/1", asserted, Some(TOKEN)),
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "GET /api/demo/stream/1 with {asserted:?} must be refused"
        );
    }

    // `public` route: any level, including none at all, passes.
    for asserted in [
        Some(Auth::Public),
        Some(Auth::App),
        Some(Auth::Media),
        Some(Auth::Download),
        None,
    ] {
        let response = oneshot(
            &mounted,
            request_with(Method::GET, "/api/demo/ping", asserted, Some(TOKEN)),
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "GET /api/demo/ping with {asserted:?} must be served"
        );
    }
}

/// An `X-MT-Auth` value outside the four documented levels is not a level, so it must
/// fail a non-public route rather than be ignored.
#[tokio::test]
async fn an_unknown_auth_value_fails_closed() {
    let sdk = sdk(None);
    let mounted = sdk.mount();
    let request = axum::http::Request::builder()
        .method(Method::GET)
        .uri("/api/demo/items")
        .header(sdk::INTERNAL_TOKEN_HEADER, header_value(TOKEN))
        .header(sdk::AUTH_HEADER, header_value("superuser"))
        .body(axum::body::Body::empty())
        .expect("valid request");
    assert_eq!(
        oneshot(&mounted, request).await.status(),
        StatusCode::UNAUTHORIZED
    );

    // ... while the same unknown value on a `public` route is harmless, because
    // `public` accepts anything the gateway decided to forward.
    let request = axum::http::Request::builder()
        .method(Method::GET)
        .uri("/api/demo/ping")
        .header(sdk::INTERNAL_TOKEN_HEADER, header_value(TOKEN))
        .header(sdk::AUTH_HEADER, header_value("superuser"))
        .body(axum::body::Body::empty())
        .expect("valid request");
    assert_eq!(oneshot(&mounted, request).await.status(), StatusCode::OK);
}

/// The header must be re-checked by the SDK even though the gateway already answered
/// 401 to the client — that is what "双重保险" means. This case proves the check is
/// keyed by the *matched* route rather than by the request path, so a parametrised
/// route is covered as well.
#[tokio::test]
async fn the_check_uses_the_matched_route_for_parametrised_paths() {
    let sdk = sdk(None);
    let mounted = sdk.mount();
    for item_id in [1u64, 2, 99] {
        let path = format!("/api/demo/items/{item_id}");
        let response = oneshot(
            &mounted,
            request_with(Method::GET, &path, Some(Auth::Public), Some(TOKEN)),
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "{path} must be covered by the route table"
        );
    }
    // And the allowed level works on a parametrised route.
    let response = oneshot(
        &mounted,
        request_with(
            Method::GET,
            "/api/demo/items/2",
            Some(Auth::App),
            Some(TOKEN),
        ),
    )
    .await;
    let body = json_body(response).await;
    assert_eq!(body["name"], "beta", "{body}");
}

// --------------------------------------------------------------------------- //
// Acceptance 4 · the five /internal/* endpoints
// --------------------------------------------------------------------------- //

/// 03 §3.3 lists exactly five endpoints; all five must answer, each with the shape the
/// section describes.
#[tokio::test]
async fn all_five_internal_endpoints_answer() {
    let sdk = sdk(None);
    let mounted = sdk.mount();
    sdk.handle().mark_ready();

    // GET /internal/health — "进程能响应就返回 200".
    let (status, content_type, body) =
        read(oneshot(&mounted, request(Method::GET, "/internal/health", None)).await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "ok");
    assert_eq!(
        content_type.as_deref(),
        Some("text/plain; charset=utf-8"),
        "health is a plain-text probe, not JSON"
    );

    // GET /internal/ready — 200 once ready.
    let (status, body) =
        status_and_body(oneshot(&mounted, request(Method::GET, "/internal/ready", None)).await)
            .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ready: serde_json::Value = serde_json::from_str(&body).expect("JSON");
    assert_eq!(ready["ready"], true);
    assert_eq!(ready["generation"], 7);

    // POST /internal/drain — `{"inflight": n, "tasks": [...]}`.
    let (status, body) =
        status_and_body(oneshot(&mounted, request(Method::POST, "/internal/drain", None)).await)
            .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let drain: serde_json::Value = serde_json::from_str(&body).expect("JSON");
    assert_eq!(drain["inflight"], 0);
    assert_eq!(drain["tasks"], serde_json::json!([]));

    // GET /internal/state — the handover summary.
    let (status, body) =
        status_and_body(oneshot(&mounted, request(Method::GET, "/internal/state", None)).await)
            .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let state: serde_json::Value = serde_json::from_str(&body).expect("JSON");
    assert_eq!(state["module_id"], "demo");
    assert_eq!(state["generation"], 7);
    assert_eq!(state["phase"], "draining", "the drain call above ran first");
    assert_eq!(state["state_version"], 1);
    assert_eq!(state["drain"], "drained");
    assert!(state["checkpoint"].is_object(), "{state}");

    // GET /internal/metrics — Prometheus text.
    let (status, content_type, body) =
        read(oneshot(&mounted, request(Method::GET, "/internal/metrics", None)).await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        content_type.as_deref(),
        Some("text/plain; version=0.0.4; charset=utf-8")
    );
    assert!(body.contains("mt_module_ready 1"), "{body}");
    assert!(body.contains("mt_module_generation 7"), "{body}");
}

/// `/internal/ready` must answer 503 while the module is not ready, because 04 §1
/// decides `degraded` from three consecutive failures of exactly this probe.
#[tokio::test]
async fn readiness_reports_not_ready_before_the_module_says_so() {
    let sdk = sdk(None);
    let mounted = sdk.mount();
    // Phase is `starting` and the module itself claims to be ready, so the phase is
    // what makes this a 503.
    let (status, body) =
        status_and_body(oneshot(&mounted, request(Method::GET, "/internal/ready", None)).await)
            .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    let body: serde_json::Value = serde_json::from_str(&body).expect("JSON");
    assert_eq!(body["ready"], false);
    assert_eq!(body["phase"], "starting");
    assert!(body["reason"].as_str().is_some_and(|text| !text.is_empty()));

    // Ready phase, but the module reports a failing dependency.
    sdk.handle().mark_ready();
    sdk.module()
        .set_readiness(sdk::module::Readiness::Degraded {
            reason: "storaged unreachable".to_string(),
        });
    let (status, body) =
        status_and_body(oneshot(&mounted, request(Method::GET, "/internal/ready", None)).await)
            .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let body: serde_json::Value = serde_json::from_str(&body).expect("JSON");
    assert_eq!(body["reason"], "storaged unreachable");
    assert_eq!(body["phase"], "ready");

    // Recovering is a plain `mark_ready` after the module fixes itself.
    sdk.module().set_readiness(sdk::module::Readiness::Ready);
    let status = oneshot(&mounted, request(Method::GET, "/internal/ready", None))
        .await
        .status();
    assert_eq!(status, StatusCode::OK);
}

/// `POST /internal/drain` is repeatable (03 §3.3: "之后可以反复调用来查询进度") and
/// the in-flight count follows a request that is still running.
#[tokio::test]
async fn drain_is_repeatable_and_reports_inflight_requests() {
    let sdk = sdk(None);
    let mounted = sdk.mount();
    sdk.handle().mark_ready();

    let first =
        json_body(oneshot(&mounted, request(Method::POST, "/internal/drain", None)).await).await;
    assert_eq!(first["inflight"], 0);
    let second =
        json_body(oneshot(&mounted, request(Method::POST, "/internal/drain", None)).await).await;
    assert_eq!(second["inflight"], 0);
    assert_eq!(sdk.handle().phase(), sdk::module::ModulePhase::Draining);

    // An in-flight request is visible to a holder of the registry, which is what the
    // endpoint reports; the end-to-end path over a socket is exercised in `uds.rs`.
    let guard = sdk.drain_registry().enter();
    assert_eq!(sdk.drain_registry().inflight(), 1);
    let snapshot =
        json_body(oneshot(&mounted, request(Method::POST, "/internal/drain", None)).await).await;
    assert_eq!(snapshot["inflight"], 1);
    guard.release();
    let snapshot =
        json_body(oneshot(&mounted, request(Method::POST, "/internal/drain", None)).await).await;
    assert_eq!(snapshot["inflight"], 0);
}

// --------------------------------------------------------------------------- //
// Route table enforcement (03 §1) and the business routes
// --------------------------------------------------------------------------- //

/// 03 §1: a module may neither add a route nor declare one it does not serve. The
/// mount refuses both rather than warning.
#[tokio::test]
async fn a_module_that_registers_an_undeclared_route_cannot_mount() {
    use axum::routing::get;
    use sdk::{Module, ModuleManifest, ModuleRoutes};

    #[derive(Debug)]
    struct ExtraRoute {
        manifest: ModuleManifest,
    }

    impl Module for ExtraRoute {
        fn manifest(&self) -> &ModuleManifest {
            &self.manifest
        }

        fn routes(self: std::sync::Arc<Self>) -> ModuleRoutes {
            // One declared route plus one the manifest never mentions.
            ModuleRoutes::new()
                .route(
                    "demo.ping",
                    "GET",
                    "/api/demo/ping",
                    get(|| async { "pong" }),
                )
                .route(
                    "demo.secret",
                    "GET",
                    "/api/secret",
                    get(|| async { "leak" }),
                )
        }
    }

    let manifest = manifest();
    let module = std::sync::Arc::new(ExtraRoute { manifest });
    let error = sdk::Sdk::new(module, context(None)).expect_err("an extra route must be refused");
    assert_eq!(error.code(), "route_set_mismatch");
    let text = error.to_string();
    assert!(text.contains("demo.secret"), "{text}");
    assert!(text.contains("Refusing to start"), "{text}");
}

/// The mirror image: a manifest row with no handler is refused, so the gateway can
/// never route to a 404.
#[tokio::test]
async fn a_module_that_omits_a_declared_route_cannot_mount() {
    use axum::routing::get;
    use sdk::{Module, ModuleManifest, ModuleRoutes};

    #[derive(Debug)]
    struct MissingRoute {
        manifest: ModuleManifest,
    }

    impl Module for MissingRoute {
        fn manifest(&self) -> &ModuleManifest {
            &self.manifest
        }

        fn routes(self: std::sync::Arc<Self>) -> ModuleRoutes {
            ModuleRoutes::new().route(
                "demo.ping",
                "GET",
                "/api/demo/ping",
                get(|| async { "pong" }),
            )
        }
    }

    let module = std::sync::Arc::new(MissingRoute {
        manifest: manifest(),
    });
    let error = sdk::Sdk::new(module, context(None)).expect_err("an unimplemented route must fail");
    assert_eq!(error.code(), "route_set_mismatch");
    assert!(error.to_string().contains("not registered"), "{error}");
}

/// A business route inside `/internal/` would shadow the SDK's own endpoints, so the
/// mount refuses it (03 §3.3 reserves the namespace).
#[tokio::test]
async fn a_business_route_inside_the_internal_namespace_is_refused() {
    use axum::routing::get;
    use sdk::{Module, ModuleManifest, ModuleRoutes};

    #[derive(Debug)]
    struct Shadowing {
        manifest: ModuleManifest,
    }

    impl Module for Shadowing {
        fn manifest(&self) -> &ModuleManifest {
            &self.manifest
        }

        fn routes(self: std::sync::Arc<Self>) -> ModuleRoutes {
            ModuleRoutes::new()
                .route(
                    "demo.ping",
                    "GET",
                    "/api/demo/ping",
                    get(|| async { "pong" }),
                )
                .route(
                    "demo.items",
                    "GET",
                    "/api/demo/items",
                    get(|| async { "[]" }),
                )
                .route(
                    "demo.item",
                    "GET",
                    "/api/demo/items/{item_id}",
                    get(|| async { "{}" }),
                )
                .route(
                    "demo.stream",
                    "GET",
                    "/api/demo/stream/{item_id}",
                    get(|| async { "" }),
                )
                .route(
                    "demo.health",
                    "GET",
                    "/internal/health",
                    get(|| async { "shadow" }),
                )
        }
    }

    let mut manifest = manifest();
    manifest.routes.push(contracts::manifest::ModuleRoute {
        id: "demo.health".to_string(),
        method: "GET".to_string(),
        path: "/internal/health".to_string(),
        auth: "public".to_string(),
        timeout_ms: 0,
        stream: false,
    });
    let module = std::sync::Arc::new(Shadowing { manifest });
    let error = sdk::Sdk::new(module, context(None)).expect_err("a reserved path must be refused");
    assert_eq!(error.code(), "reserved_path");
    assert!(error.to_string().contains("/internal/health"), "{error}");
}

/// The business routes themselves: JSON shapes, a 404 with FastAPI's envelope, and
/// the request counter that `/internal/state` reports.
#[tokio::test]
async fn the_business_routes_serve_their_declared_shapes() {
    let sdk = sdk(None);
    let mounted = sdk.mount();

    let body = json_body(
        oneshot(
            &mounted,
            request_with(Method::GET, "/api/demo/items", Some(Auth::App), Some(TOKEN)),
        )
        .await,
    )
    .await;
    assert_eq!(body["items"].as_array().expect("an array").len(), 2);
    assert_eq!(body["items"][1]["item_id"], 2);

    let body = json_body(
        oneshot(
            &mounted,
            request_with(
                Method::GET,
                "/api/demo/items/1",
                Some(Auth::App),
                Some(TOKEN),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(body, serde_json::json!({"item_id": 1, "name": "alpha"}));

    // An out-of-range id is a 404 with the frozen envelope, not an empty 200.
    let (status, body) = status_and_body(
        oneshot(
            &mounted,
            request_with(
                Method::GET,
                "/api/demo/items/99",
                Some(Auth::App),
                Some(TOKEN),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, r#"{"detail":"Not Found"}"#);

    // The streaming route still goes through the same layers.
    let (status, content_type, body) = read(
        oneshot(
            &mounted,
            request_with(
                Method::GET,
                "/api/demo/stream/3",
                Some(Auth::Media),
                Some(TOKEN),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(content_type.as_deref(), Some("text/plain; charset=utf-8"));
    assert_eq!(body, "demo-stream:3");

    // Every hit was counted, and the count is what the checkpoint reports.
    assert_eq!(sdk.module().hits(), 4);
    let state =
        json_body(oneshot(&mounted, request(Method::GET, "/internal/state", None)).await).await;
    assert_eq!(state["checkpoint"]["hits"], 4);
}

/// An unknown path 404s without the token check firing first: axum's fallback is
/// outside the layer stack, and a caller that guesses a URL learns nothing.
#[tokio::test]
async fn an_unknown_business_path_is_a_plain_404() {
    let sdk = sdk(None);
    let mounted = sdk.mount();
    let response = oneshot(
        &mounted,
        request_with(Method::GET, "/api/demo/nope", Some(Auth::App), Some(TOKEN)),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

/// After the process is stopping, a new business request is refused with the module
/// envelope of 03 §1.1, so the gateway's client sees a `503` rather than a connection
/// error.
#[tokio::test]
async fn a_stopped_module_refuses_new_requests_with_the_module_envelope() {
    let sdk = sdk(None);
    let mounted = sdk.mount();
    sdk.handle().mark_stopped();
    let (status, body) = status_and_body(
        oneshot(
            &mounted,
            request_with(
                Method::GET,
                "/api/demo/ping",
                Some(Auth::Public),
                Some(TOKEN),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        body,
        r#"{"detail":"模块暂不可用","code":"module_unavailable","module":"demo"}"#
    );
    // `/internal/*` keeps answering after a stop so the host can still read the last
    // metrics and state.
    assert_eq!(
        oneshot(&mounted, request(Method::GET, "/internal/health", None))
            .await
            .status(),
        StatusCode::OK
    );
}

/// The metrics counter follows real requests: `/internal/metrics` is the operator's
/// window into a module, so it cannot be a stub.
#[tokio::test]
async fn metrics_count_served_and_rejected_requests() {
    let sdk = sdk(None);
    let mounted = sdk.mount();
    sdk.handle().mark_ready();

    oneshot(
        &mounted,
        request_with(
            Method::GET,
            "/api/demo/ping",
            Some(Auth::Public),
            Some(TOKEN),
        ),
    )
    .await;
    // A rejected request is counted too: it reached the route, so its 401 is a
    // sample of this route's traffic.
    oneshot(
        &mounted,
        request_with(
            Method::GET,
            "/api/demo/items",
            Some(Auth::Public),
            Some(TOKEN),
        ),
    )
    .await;

    assert_eq!(sdk.metrics().requests("GET", 200), 1);
    assert_eq!(sdk.metrics().requests("GET", 401), 1);
    assert_eq!(sdk.metrics().observed("GET"), 2);

    let (_, _, body) =
        read(oneshot(&mounted, request(Method::GET, "/internal/metrics", None)).await).await;
    assert!(
        body.contains(r#"mt_module_requests_total{method="GET",status="200"} 1"#),
        "{body}"
    );
    assert!(
        body.contains(r#"mt_module_requests_total{method="GET",status="401"} 1"#),
        "{body}"
    );
    assert!(body.contains("mt_module_ready 1"), "{body}");
}
