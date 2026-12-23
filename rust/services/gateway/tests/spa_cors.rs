//! The layering, the SPA fallback and CORS: the three behaviours that only exist as an
//! *order* and therefore cannot be tested as isolated functions.
//!
//! | acceptance item | test |
//! |---|---|
//! | deep link unauthenticated → 200 + text/html + index | [`a_deep_link_becomes_the_login_page`] |
//! | `/api/*` unauthenticated → 401, not rewritten | [`an_api_401_is_never_rewritten`] |
//! | a rewritten response has no CORS headers (DIFF-069) | [`a_rewritten_response_loses_its_cors_headers`] |
//! | a preflight never reaches Auth | [`a_preflight_is_answered_before_auth`] |
//! | `/assetsfoo` is no longer public (DIFF-068) | [`assetsfoo_is_no_longer_public`] |
//! | gzip on JSON, off for streams (DIFF-013) | [`json_is_gzipped_and_a_stream_is_not`] |

mod support;

use std::io::Read;

use axum::http::StatusCode;
use support::{basic_header, Harness, HarnessConfig, Reply};

const INDEX: &str = "<!doctype html><html><head><title>MediaTree</title></head><body><div id=\"root\"></div></body></html>";
const PASSWORD: &str = "B8MatrixPass1";

fn auth() -> String {
    basic_header("b8admin", PASSWORD)
}

fn with_index() -> HarnessConfig {
    HarnessConfig::configured()
        .with_index(INDEX)
        .with_module("catalog", Reply::json("{\"movies\":[]}"))
        .with_module("playback", Reply::bytes(200, "video/mp4", b"VIDEOBYTES"))
}

// --------------------------------------------------------------------------- //
// SPA fallback
// --------------------------------------------------------------------------- //

#[tokio::test]
async fn a_deep_link_becomes_the_login_page() {
    let harness = Harness::start(with_index()).await;
    for path in ["/", "/settings/deep", "/detail/5", "/nonexistent-page"] {
        let (status, headers, body) = harness.get(path).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert_eq!(
            headers.get("content-type").map(String::as_str),
            Some("text/html; charset=utf-8"),
            "{path}"
        );
        assert_eq!(String::from_utf8_lossy(&body), INDEX, "{path}");
    }
}

#[tokio::test]
async fn an_api_401_is_never_rewritten() {
    let harness = Harness::start(with_index()).await;
    let (status, headers, body) = harness.get("/api/folders").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        headers.get("content-type").map(String::as_str),
        Some("application/json")
    );
    assert_eq!(
        String::from_utf8_lossy(&body),
        "{\"detail\":\"Unauthorized\"}"
    );
    // The three paths the Python comment calls out by name.
    for path in ["/api/setup/status", "/api/setup/save", "/api/update/check"] {
        let (status, _, body) = harness.get(path).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
        assert!(
            String::from_utf8_lossy(&body).contains("Unauthorized"),
            "{path}"
        );
    }
}

#[tokio::test]
async fn an_authenticated_deep_link_is_still_the_index() {
    // A logged-in user hitting a deep link gets the SPA shell, not a 404: the route exists
    // only in the browser's router.
    let harness = Harness::start(with_index()).await;
    let (status, _, body) = harness
        .request("GET", "/settings/deep", &[("authorization", &auth())], None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(String::from_utf8_lossy(&body), INDEX);
}

#[tokio::test]
async fn without_an_index_html_a_deep_link_is_a_raw_401() {
    // `INDEX_HTML == ""` is the pure-backend development shape (spec section 2.5). The
    // gateway must behave like a backend there rather than inventing an index.
    let harness =
        Harness::start(HarnessConfig::configured().with_module("catalog", Reply::json("{}"))).await;
    let (status, _, _) = harness.get("/settings/deep").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_head_deep_link_has_the_length_but_no_body() {
    let harness = Harness::start(with_index()).await;
    let (status, headers, body) = harness.request("HEAD", "/settings/deep", &[], None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get("content-length").map(String::as_str),
        Some(INDEX.len().to_string().as_str())
    );
    assert!(body.is_empty(), "a HEAD body must be empty");
}

#[tokio::test]
async fn the_brand_files_keep_their_own_status() {
    let harness = Harness::start(with_index()).await;
    // The brand files are public, so they reach the static layer; a missing one is a 404
    // that the SPA must not rewrite (condition 6).
    for path in ["/login-logo.png", "/site-logo.png"] {
        let (status, _, _) = harness.get(path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
    }
    // `/Login-logo.png` is not in the public set (case sensitive), so Auth answers 401 and
    // the SPA *does* rewrite it - the user sees the login page instead of an image error.
    let (status, _, body) = harness.get("/Login-logo.png").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(String::from_utf8_lossy(&body), INDEX);
}

#[tokio::test]
async fn a_static_404_is_not_rewritten_even_with_an_index() {
    let harness = Harness::start(with_index()).await;
    for path in [
        "/assets/index-missing.js",
        "/assetsfoo",
        "/assetsfoo/api/folders",
        "/fonts/missing.woff2",
        "/fonts",
    ] {
        let (status, _, body) = harness.get(path).await;
        // `/assetsfoo` and `/fonts` are *not* public paths, so they are 401 (DIFF-068 for
        // the first); the others are public-then-404. Neither is ever index.html.
        assert_ne!(status, StatusCode::OK, "{path} must not be rewritten");
        assert_ne!(
            String::from_utf8_lossy(&body),
            INDEX,
            "{path} must not be the index"
        );
    }
}

// --------------------------------------------------------------------------- //
// DIFF-068
// --------------------------------------------------------------------------- //

#[tokio::test]
async fn assetsfoo_is_no_longer_public() {
    // Python's `startswith("/assets")` made `/assetsfoo` public, so it got the static
    // layer's 404. DIFF-068 adds a segment boundary, so it is app-authenticated now: an
    // unauthenticated request is 401.
    let harness = Harness::start(with_index()).await;
    let (status, _, body) = harness.get("/assetsfoo/api/folders").await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "DIFF-068: /assetsfoo must be 401, got {status} with body {:?}",
        String::from_utf8_lossy(&body)
    );
    let (status, _, _) = harness.get("/assetsfoo").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // With credentials it becomes a plain 404 (there is no such route).
    let (status, _, _) = harness
        .request(
            "GET",
            "/assetsfoo/api/folders",
            &[("authorization", &auth())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_percent_encoded_traversal_is_not_public_any_more() {
    // The shape from spec section 2.4: `/assets%2f..%2fapi%2ffolders` decodes to
    // `/assets/../api/folders`, which Python's prefix test let through. Normalising first
    // turns it into `/api/folders`, which is app-authenticated either way - so the
    // correction is that it is now 401 without credentials instead of reaching the static
    // layer.
    let harness = Harness::start(with_index()).await;
    let (status, _, body) = harness.get("/assets%2f..%2fapi%2ffolders").await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "body: {:?}",
        String::from_utf8_lossy(&body)
    );
    // A real asset is unaffected.
    let (status, _, _) = harness.get("/assets/index-abc.js").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "still the static 404");
}

#[tokio::test]
async fn a_real_asset_is_served_while_unauthenticated() {
    let harness = Harness::start(with_index()).await;
    harness
        .dir
        .write("dist/assets/index-abc.js", b"console.log(1)");
    let (status, headers, body) = harness.get("/assets/index-abc.js").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get("cache-control").map(String::as_str),
        Some("public, max-age=31536000, immutable")
    );
    assert_eq!(body, b"console.log(1)");
    // `/modules/*` works the same way (03 section 7).
    harness
        .dir
        .write("dist/modules/home/1.2.00-3f9a1c/index.js", b"export{}");
    let (status, headers, body) = harness.get("/modules/home/1.2.00-3f9a1c/index.js").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get("cache-control").map(String::as_str),
        Some("public, max-age=31536000, immutable")
    );
    assert_eq!(body, b"export{}");
}

// --------------------------------------------------------------------------- //
// CORS
// --------------------------------------------------------------------------- //

#[tokio::test]
async fn a_preflight_is_answered_before_auth() {
    // No credentials, and the answer is 200 OK: CORS is outside Auth, so a preflight never
    // reaches it (spec section 7.2).
    let harness = Harness::start(with_index()).await;
    let (status, headers, body) = harness
        .request(
            "OPTIONS",
            "/api/folders",
            &[
                ("origin", "capacitor://localhost"),
                ("access-control-request-method", "GET"),
                (
                    "access-control-request-headers",
                    "authorization,x-mediatree-media-token",
                ),
            ],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(String::from_utf8_lossy(&body), "OK");
    assert_eq!(
        headers
            .get("access-control-allow-origin")
            .map(String::as_str),
        Some("*")
    );
    // The requested headers are mirrored back, which is what makes Android's custom header
    // survive its preflight.
    assert_eq!(
        headers
            .get("access-control-allow-headers")
            .map(String::as_str),
        Some("authorization,x-mediatree-media-token")
    );
    assert_eq!(
        headers.get("access-control-max-age").map(String::as_str),
        Some("600")
    );
    // No credentials header: it would force the origin to be echoed and break `*`.
    assert!(!headers.contains_key("access-control-allow-credentials"));
    // And no expose headers (spec section 7.3).
    assert!(!headers.contains_key("access-control-expose-headers"));
}

#[tokio::test]
async fn an_options_without_acrm_still_reaches_auth() {
    // Not a preflight, so it goes through the normal path and is 401.
    let harness = Harness::start(with_index()).await;
    let (status, _, _) = harness
        .request(
            "OPTIONS",
            "/api/folders",
            &[("origin", "https://a.example")],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // And an OPTIONS with no Origin is not CORS at all.
    let (status, _, _) = harness.request("OPTIONS", "/api/folders", &[], None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_401_keeps_its_cors_headers() {
    // CORS wraps Auth, so the inner 401 gets the header.
    let harness = Harness::start(with_index()).await;
    let (status, headers, _) = harness
        .request(
            "GET",
            "/api/folders",
            &[("origin", "https://a.example")],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        headers
            .get("access-control-allow-origin")
            .map(String::as_str),
        Some("*")
    );
}

#[tokio::test]
async fn a_rewritten_response_loses_its_cors_headers() {
    // DIFF-069, measured in Python and approved as-is: the SPA builds a brand-new response
    // outside CORS, so the rewritten index.html has no `Access-Control-Allow-Origin`.
    let harness = Harness::start(with_index()).await;
    let (status, headers, body) = harness
        .request(
            "GET",
            "/nonexistent-page",
            &[("origin", "https://a.example")],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(String::from_utf8_lossy(&body), INDEX);
    assert!(
        !headers.contains_key("access-control-allow-origin"),
        "DIFF-069: a rewritten response must not carry ACAO, headers: {headers:?}"
    );
}

#[tokio::test]
async fn no_origin_means_no_cors_headers_at_all() {
    let harness = Harness::start(with_index()).await;
    let (_, headers, _) = harness
        .request("GET", "/api/folders", &[("authorization", &auth())], None)
        .await;
    assert!(!headers.contains_key("access-control-allow-origin"));
}

// --------------------------------------------------------------------------- //
// gzip (DIFF-013)
// --------------------------------------------------------------------------- //

#[tokio::test]
async fn json_is_gzipped_and_a_stream_is_not() {
    let big_json = format!("{{\"movies\":[{}]}}", "\"x\",".repeat(2000));
    let harness = Harness::start(
        HarnessConfig::configured()
            .with_module("catalog", Reply::json(&big_json))
            .with_module("playback", Reply::bytes(200, "video/mp4", &vec![7u8; 8192])),
    )
    .await;

    // JSON: compressed.
    let (status, headers, body) = harness
        .request(
            "GET",
            "/api/folders",
            &[("authorization", &auth()), ("accept-encoding", "gzip")],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get("content-encoding").map(String::as_str),
        Some("gzip"),
        "headers: {headers:?}"
    );
    assert_eq!(
        headers.get("vary").map(String::as_str),
        Some("accept-encoding")
    );
    let mut decoder = flate2::read::GzDecoder::new(body.as_slice());
    let mut restored = String::new();
    decoder.read_to_string(&mut restored).expect("valid gzip");
    assert_eq!(
        restored, big_json,
        "the decompressed body must be identical"
    );

    // A byte stream with the same `Accept-Encoding`: untouched.
    let (status, headers, body) = harness
        .request(
            "GET",
            "/api/media/x.mkv",
            &[("authorization", &auth()), ("accept-encoding", "gzip")],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        !headers.contains_key("content-encoding"),
        "a byte stream must not be compressed, headers: {headers:?}"
    );
    assert_eq!(body, vec![7u8; 8192]);
}

#[tokio::test]
async fn a_client_that_does_not_offer_gzip_gets_plain_json() {
    let big_json = format!("{{\"movies\":[{}]}}", "\"x\",".repeat(2000));
    let harness =
        Harness::start(HarnessConfig::configured().with_module("catalog", Reply::json(&big_json)))
            .await;
    let (_, headers, body) = harness
        .request("GET", "/api/folders", &[("authorization", &auth())], None)
        .await;
    assert!(!headers.contains_key("content-encoding"));
    assert_eq!(String::from_utf8_lossy(&body), big_json);
}

#[tokio::test]
async fn a_partial_response_is_never_gzipped() {
    let slice = vec![1u8; 4096];
    let harness = Harness::start(HarnessConfig::configured().with_module(
        "playback",
        Reply {
            status: 206,
            headers: vec![
                ("content-type".to_string(), "video/mp4".to_string()),
                ("content-range".to_string(), "bytes 0-4095/8192".to_string()),
                ("content-length".to_string(), slice.len().to_string()),
            ],
            body: slice.clone(),
            chunks: Vec::new(),
            delay_ms: 0,
            hold_open_ms: 0,
        },
    ))
    .await;
    let (status, headers, body) = harness
        .request(
            "GET",
            "/api/stream/5",
            &[("authorization", &auth()), ("accept-encoding", "gzip")],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert!(!headers.contains_key("content-encoding"));
    assert_eq!(body, slice);
}

// --------------------------------------------------------------------------- //
// the local routes, through the real router
// --------------------------------------------------------------------------- //

#[tokio::test]
async fn the_health_route_reports_the_two_checks() {
    let harness = Harness::start(with_index()).await;
    let (status, headers, body) = harness.get("/api/health").await;
    assert_eq!(
        headers.get("content-type").map(String::as_str),
        Some("application/json")
    );
    let text = String::from_utf8_lossy(&body).to_string();
    assert!(text.contains("\"checks\""), "{text}");
    assert!(text.contains("data_dir_writable"), "{text}");
    // No storage socket is configured, so the database check fails and the route reports
    // 503 - the honest answer, since the gateway cannot verify storage.
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(text.contains("\"database\":false"), "{text}");
}

#[tokio::test]
async fn login_and_setup_go_through_the_router() {
    // Already configured: setup is 409, login with the right password is 200 + a token.
    let harness = Harness::start(HarnessConfig::configured()).await;
    let (status, _, body) = harness
        .request(
            "POST",
            "/api/auth/setup",
            &[("content-type", "application/json")],
            Some("{\"username\":\"attacker\",\"password\":\"longenough\"}"),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(String::from_utf8_lossy(&body).contains("already initialized"));

    let credentials = auth();
    let (status, _, body) = harness
        .request(
            "POST",
            "/api/auth/login",
            &[("content-type", "application/json")],
            Some("{\"username\":\"b8admin\",\"password\":\"B8MatrixPass1\"}"),
        )
        .await;
    // No Authorization header is needed for login: it is public.
    assert_eq!(
        status,
        StatusCode::OK,
        "body: {:?}",
        String::from_utf8_lossy(&body)
    );
    let text = String::from_utf8_lossy(&body).to_string();
    assert!(text.contains("\"ok\":true"), "{text}");
    assert!(text.contains("\"token\":\"auth:"), "{text}");

    let _ = credentials;
}

#[tokio::test]
async fn a_login_with_the_wrong_password_is_401_with_the_frozen_detail() {
    let harness = Harness::start(HarnessConfig::configured()).await;
    let (status, _, body) = harness
        .request(
            "POST",
            "/api/auth/login",
            &[("content-type", "application/json")],
            Some("{\"username\":\"b8admin\",\"password\":\"wrong-password\"}"),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        String::from_utf8_lossy(&body),
        "{\"detail\":\"Invalid credentials\"}"
    );
}

#[tokio::test]
async fn the_media_token_route_requires_a_session_and_issues_one() {
    let harness = Harness::start(HarnessConfig::configured()).await;
    let (status, _, _) = harness.request("POST", "/api/media-token", &[], None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _, body) = harness
        .request(
            "POST",
            "/api/media-token",
            &[("authorization", &auth())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let text = String::from_utf8_lossy(&body).to_string();
    assert!(text.contains("\"token\":\"media:"), "{text}");
    assert!(text.contains("\"expires_at\":"), "{text}");
}

// --------------------------------------------------------------------------- //
// download tokens (DIFF-003)
// --------------------------------------------------------------------------- //

#[tokio::test]
async fn a_download_token_is_minted_only_for_a_download_route() {
    let harness = Harness::start(
        HarnessConfig::configured()
            .with_module("backup", Reply::bytes(200, "application/gzip", b"ARCHIVE")),
    )
    .await;
    // For `/api/media/...` - a route that is not `download`-level - the request is refused:
    // a token may never exceed the route it names.
    let (status, _, body) = harness
        .request(
            "POST",
            "/api/download-token",
            &[
                ("authorization", &auth()),
                ("content-type", "application/json"),
            ],
            Some("{\"method\":\"GET\",\"path\":\"/api/media/JAV/x.mkv\"}"),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "body: {:?}",
        String::from_utf8_lossy(&body)
    );

    // For `/api/backup?backup_type=full` it is minted.
    let (status, _, body) = harness
        .request(
            "POST",
            "/api/download-token",
            &[
                ("authorization", &auth()),
                ("content-type", "application/json"),
            ],
            Some("{\"method\":\"GET\",\"path\":\"/api/backup?backup_type=full\"}"),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "body: {:?}",
        String::from_utf8_lossy(&body)
    );
    let text = String::from_utf8_lossy(&body).to_string();
    assert!(text.contains("\"token\":\"download:"), "{text}");
    assert!(text.contains("\"expires_at\":"), "{text}");
}

#[tokio::test]
async fn a_download_token_opens_its_route_exactly_once() {
    let harness = Harness::start(
        HarnessConfig::configured()
            .with_module("backup", Reply::bytes(200, "application/gzip", b"ARCHIVE")),
    )
    .await;
    let (_, _, body) = harness
        .request(
            "POST",
            "/api/download-token",
            &[
                ("authorization", &auth()),
                ("content-type", "application/json"),
            ],
            Some("{\"method\":\"GET\",\"path\":\"/api/backup?backup_type=full\"}"),
        )
        .await;
    let token = String::from_utf8_lossy(&body)
        .split("\"token\":\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("a token")
        .to_string();

    // First use, with no Authorization header at all - that is the whole point.
    let (status, _, body) = harness
        .get(&format!("/api/backup?backup_type=full&dl={token}"))
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "body: {:?}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(body, b"ARCHIVE");

    // Second use: refused. A single-use token cannot be replayed by a download manager
    // that retries.
    let (status, _, _) = harness
        .get(&format!("/api/backup?backup_type=full&dl={token}"))
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_download_token_does_not_open_a_different_route() {
    let harness = Harness::start(
        HarnessConfig::configured()
            .with_module("backup", Reply::bytes(200, "application/gzip", b"ARCHIVE"))
            .with_module("catalog", Reply::json("{\"movies\":[]}")),
    )
    .await;
    let (_, _, body) = harness
        .request(
            "POST",
            "/api/download-token",
            &[
                ("authorization", &auth()),
                ("content-type", "application/json"),
            ],
            Some("{\"method\":\"GET\",\"path\":\"/api/backup?backup_type=full\"}"),
        )
        .await;
    let token = String::from_utf8_lossy(&body)
        .split("\"token\":\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .unwrap()
        .to_string();

    // Another query string on the same path is a different binding.
    let (status, _, _) = harness
        .get(&format!("/api/backup?backup_type=core&dl={token}"))
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // And so is another path.
    let (status, _, _) = harness.get(&format!("/api/folders?dl={token}")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_forged_download_token_is_refused() {
    let harness = Harness::start(
        HarnessConfig::configured()
            .with_module("backup", Reply::bytes(200, "application/gzip", b"ARCHIVE")),
    )
    .await;
    // Signed with the published default secret, like F-04.
    let signer =
        gateway::download::DownloadSigner::new("mediatree-uninitialized-token-secret", true);
    let now = mt_auth::now_unix();
    let forged = signer
        .mint("GET", "/api/backup?backup_type=full", now + 60, "nonce")
        .unwrap();
    let (status, _, _) = harness
        .get(&format!("/api/backup?backup_type=full&dl={forged}"))
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_download_token_needs_a_session_to_be_minted() {
    let harness = Harness::start(HarnessConfig::configured()).await;
    let (status, _, _) = harness
        .request(
            "POST",
            "/api/download-token",
            &[],
            Some("{\"method\":\"GET\",\"path\":\"/api/backup\"}"),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn an_uninitialised_install_mints_no_download_token() {
    // DIFF-004 applies here too: no administrator, no token of any family.
    let harness = Harness::start(HarnessConfig::default()).await;
    let (status, _, _) = harness
        .request(
            "POST",
            "/api/download-token",
            &[("authorization", &basic_header("admin", "anything"))],
            Some("{\"method\":\"GET\",\"path\":\"/api/backup\"}"),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

// --------------------------------------------------------------------------- //
// ordering
// --------------------------------------------------------------------------- //

#[tokio::test]
async fn the_layer_order_is_spa_then_cors_then_auth() {
    // One test that pins all three relations at once, because a change to any single layer's
    // position breaks exactly one of them:
    //
    // 1. SPA outside CORS: a rewritten response has no CORS header (DIFF-069).
    // 2. CORS outside Auth: a 401 keeps its CORS header, and a preflight is 200.
    // 3. SPA outside Auth: a deep-link 401 becomes a 200 index.
    let harness = Harness::start(with_index()).await;
    let origin = ("origin", "https://a.example");

    // 1.
    let (status, headers, _) = harness.request("GET", "/deep/link", &[origin], None).await;
    assert_eq!(status, StatusCode::OK, "SPA must rewrite the 401");
    assert!(
        !headers.contains_key("access-control-allow-origin"),
        "DIFF-069"
    );

    // 2a.
    let (status, headers, _) = harness
        .request("GET", "/api/folders", &[origin], None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "SPA must not touch /api");
    assert_eq!(
        headers
            .get("access-control-allow-origin")
            .map(String::as_str),
        Some("*"),
        "CORS must add the header to the 401"
    );

    // 2b.
    let (status, _, body) = harness
        .request(
            "OPTIONS",
            "/api/folders",
            &[origin, ("access-control-request-method", "POST")],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(String::from_utf8_lossy(&body), "OK");
}
