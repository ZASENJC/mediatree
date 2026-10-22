//! Wiring: the module mounts through the SDK, and the SDK's layers still apply.
//!
//! The other two suites call the handlers directly or through a bare router, which is
//! the right level for behaviour. This one proves the two things an in-process caller
//! and the gateway rely on:
//!
//! * `sdk::Sdk::new` accepts the module, which means `verify_routes` found the
//!   registration and the generated manifest in exact agreement (ids, methods, paths) —
//!   the same table `module.json` is generated from and compared against by
//!   `tests/manifest_file.rs`;
//! * the SDK's own layers are in front of the handlers, so a request without the
//!   internal token is a `401 {"detail":"Unauthorized"}` rather than a business
//!   answer (03-contracts.md §3.2).

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderValue, Method, Request, StatusCode};
use catalog::module::{CatalogModule, LiveConfig};
use catalog::routes::ROUTES;
use sdk::{headers, ModuleContext, Sdk};
use tower::ServiceExt as _;

/// The token every test presents.
const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn fixture_db(fixtures: &common::Fixtures) -> PathBuf {
    fixtures.golden()
}

fn context() -> ModuleContext {
    ModuleContext::new(
        "catalog",
        3,
        sdk::InternalToken::parse(TOKEN).expect("a 64-hex token"),
    )
}

fn sdk(fixtures: &common::Fixtures) -> Arc<Sdk<CatalogModule>> {
    let module = Arc::new(CatalogModule::from_path(
        Some(&fixture_db(fixtures)),
        LiveConfig::default(),
    ));
    Arc::new(Sdk::new(module, context()).expect("the catalog module mounts"))
}

/// The mount succeeds, which is the whole route-table check (03 §1).
#[test]
fn module_mounts_against_its_manifest() {
    let fixtures = common::Fixtures::new();
    let sdk = sdk(&fixtures);
    let mounted = sdk.mount();
    assert_eq!(mounted.manifest().id, "catalog");
    assert_eq!(mounted.manifest().routes.len(), ROUTES.len());
    // The SDK keeps manifest order; every declared row is the one this crate
    // registered.
    let declared: Vec<&str> = mounted
        .manifest()
        .routes
        .iter()
        .map(|route| route.id.as_str())
        .collect();
    let expected: Vec<&str> = ROUTES.iter().map(|route| route.id).collect();
    assert_eq!(declared, expected);
}

/// A request without the internal token is refused by the SDK, not by a handler.
#[tokio::test]
async fn a_request_without_the_token_is_a_401() {
    let fixtures = common::Fixtures::new();
    let mounted = sdk(&fixtures).mount();
    let request = Request::builder()
        .method(Method::GET)
        .uri("/api/movies")
        .body(Body::empty())
        .expect("valid request");
    let response = mounted.oneshot(request).await.expect("infallible");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let body = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .expect("small body");
    assert_eq!(
        String::from_utf8(body.to_vec()).expect("UTF-8"),
        "{\"detail\":\"Unauthorized\"}"
    );
}

/// With the token and the gateway's `X-MT-Auth` header, the handler answers.
#[tokio::test]
async fn a_signed_request_reaches_the_handler() {
    let fixtures = common::Fixtures::new();
    let mounted = sdk(&fixtures).mount();
    let request = Request::builder()
        .method(Method::GET)
        .uri("/api/movies?limit=1")
        .header(
            headers::INTERNAL_TOKEN_HEADER,
            HeaderValue::from_static(TOKEN),
        )
        .header(headers::AUTH_HEADER, HeaderValue::from_static("app"))
        .body(Body::empty())
        .expect("valid request");
    let response = mounted.oneshot(request).await.expect("infallible");
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("body");
    let text = String::from_utf8(body.to_vec()).expect("UTF-8");
    assert!(text.starts_with("{\"movies\":["), "unexpected body: {text}");
}

/// A wrong auth level is refused: the manifest says `app`, the caller claimed
/// `public`, and 03 §3.2's "double insurance" catches it.
#[tokio::test]
async fn a_promoted_route_is_refused() {
    let fixtures = common::Fixtures::new();
    let mounted = sdk(&fixtures).mount();
    let request = Request::builder()
        .method(Method::GET)
        .uri("/api/movies")
        .header(
            headers::INTERNAL_TOKEN_HEADER,
            HeaderValue::from_static(TOKEN),
        )
        .header(headers::AUTH_HEADER, HeaderValue::from_static("public"))
        .body(Body::empty())
        .expect("valid request");
    let response = mounted.oneshot(request).await.expect("infallible");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

/// A module whose database never opened reports `Starting`, and its routes answer
/// the frozen 500 rather than a panic.
#[tokio::test]
async fn a_module_without_a_database_still_serves_500() {
    let module = Arc::new(CatalogModule::from_path(
        Some(Path::new("/definitely/not/here.db")),
        LiveConfig::default(),
    ));
    let sdk = Arc::new(Sdk::new(module, context()).expect("mounts without a database"));
    let mounted = sdk.mount();
    assert!(matches!(
        mounted.handle().phase(),
        sdk::module::ModulePhase::Starting
    ));
    let request = Request::builder()
        .method(Method::GET)
        .uri("/api/categories")
        .header(
            headers::INTERNAL_TOKEN_HEADER,
            HeaderValue::from_static(TOKEN),
        )
        .header(headers::AUTH_HEADER, HeaderValue::from_static("app"))
        .body(Body::empty())
        .expect("valid request");
    let response = mounted.oneshot(request).await.expect("infallible");
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let body = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .expect("small body");
    assert_eq!(
        String::from_utf8(body.to_vec()).expect("UTF-8"),
        "{\"detail\":\"Internal Server Error\"}"
    );
}

/// The module id has to equal `routes.yaml`'s owner, or the gateway would never
/// route to it.
#[test]
fn module_id_is_the_contract_owner() {
    assert_eq!(catalog::manifest::MODULE_ID, "catalog");
}
