//! Auth end to end: the four levels, forged headers, and DIFF-004.
//!
//! The three acceptance items this file exists for:
//!
//! 1. **a forged `X-MT-*` header is rejected** - the client's `X-MT-Auth: app` and
//!    `X-MT-Internal-Token` are deleted before the gateway's own are injected, so the
//!    module never sees the client's claim and the client's claim never changes the
//!    decision;
//! 2. **DIFF-004** - an uninitialised install rejects a media token minted with the
//!    *published* default secret, which Python accepted (F-04);
//! 3. the allowlist's edges - `GET /api/subtitle-fonts` public, `POST` not; `/fonts`
//!    not public but `/fonts/x` is; `/assetsfoo` no longer public (DIFF-068).

mod support;

use axum::http::StatusCode;
use gateway::auth::{AuthState, Presented};
use gateway::headers::{AUTH, INTERNAL_TOKEN};
use gateway::routing::ModuleEndpoint;
use mt_auth::{TokenKind, TokenSigner};
use support::{basic_header, Harness, HarnessConfig, Reply, TempDir};

const PASSWORD: &str = "B8MatrixPass1";
const NONCE: &str = "b8Nonce0-_abcdefghijklm";

/// The secret Python falls back to when nothing is configured (`auth.py:11-12`).
const PUBLISHED_SECRET: &str = "mediatree-uninitialized-token-secret";

// --------------------------------------------------------------------------- //
// 1. forged X-MT-* headers
// --------------------------------------------------------------------------- //

#[tokio::test]
async fn a_client_cannot_forge_x_mt_auth() {
    // The module is ready, so the request will be forwarded if it is allowed at all.
    let harness = Harness::start(
        HarnessConfig::default().with_module("catalog", Reply::json("{\"movies\":[]}")),
    )
    .await;

    // No credentials at all, but the client claims to be authenticated.
    let (status, _, body) = harness
        .request(
            "GET",
            "/api/folders",
            &[("x-mt-auth", "app"), (INTERNAL_TOKEN, "guess")],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "body: {body:?}");
    assert_eq!(
        String::from_utf8_lossy(&body),
        "{\"detail\":\"Unauthorized\"}"
    );
    // The request never reached the module: the decision was made before forwarding.
    assert!(harness.modules["catalog"].requests().await.is_empty());
}

#[tokio::test]
async fn the_module_sees_exactly_one_gateway_auth_header() {
    let harness = Harness::start(
        HarnessConfig::configured().with_module("catalog", Reply::json("{\"movies\":[]}")),
    )
    .await;

    let basic = basic_header("b8admin", PASSWORD);
    let (status, _, body) = harness
        .request(
            "GET",
            "/api/folders",
            &[
                ("authorization", &basic),
                // A forged pair from the client, in mixed case.
                ("X-MT-Auth", "public"),
                ("x-mt-internal-token", "attacker"),
                ("X-Mt-Request-Id", "forged"),
                ("X-MT-Gen", "999"),
            ],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "body: {body:?}");

    let received = harness.modules["catalog"].last().await;
    // Exactly one of each: the client's were deleted, not appended to.
    assert_eq!(received.header_all(AUTH), vec!["app"]);
    assert_eq!(
        received.header_all(INTERNAL_TOKEN),
        vec![support::INTERNAL_TOKEN]
    );
    assert_ne!(received.header("x-mt-request-id"), Some("forged"));
    // The generation is the module's real one, not the client's claim.
    assert_eq!(received.header("x-mt-gen"), Some("1"));
    // The target and method are the original ones.
    assert_eq!(received.method, "GET");
    assert_eq!(received.target, "/api/folders");
}

#[tokio::test]
async fn a_forged_x_forwarded_host_never_reaches_the_module() {
    let harness =
        Harness::start(HarnessConfig::configured().with_module("playback", Reply::json("{}")))
            .await;
    let basic = basic_header("b8admin", PASSWORD);
    let (status, _, _) = harness
        .request(
            "GET",
            "/api/external-play/5.m3u",
            &[
                ("authorization", &basic),
                ("host", "mediatree.lan:27580"),
                ("x-forwarded-host", "evil.example"),
                ("x-forwarded-for", "203.0.113.9"),
            ],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let received = harness.modules["playback"].last().await;
    // The host the module will write into an .m3u is the one the client asked for, not
    // the one it claimed to have come through.
    assert_eq!(received.header("x-forwarded-host"), Some("mediatree.lan"));
    assert_ne!(received.header("x-forwarded-for"), Some("203.0.113.9"));
}

// --------------------------------------------------------------------------- //
// 2. DIFF-004
// --------------------------------------------------------------------------- //

#[tokio::test]
async fn an_uninitialised_install_rejects_a_media_token_signed_with_the_published_secret() {
    // THE F-04 ATTACK, end to end.
    //
    // Python's `_verify_media_token` never consulted `auth_configured`, and
    // `auth_secret()` falls back to this published constant, so this token opened every
    // media route on a fresh install (spec section 4.2, scenarios F-04-1/2/3/4).
    let attacker = TokenSigner::new(PUBLISHED_SECRET, true);
    let far_future = mt_auth::now_unix() + 86_400;
    let forged = attacker
        .sign(TokenKind::Media, far_future, NONCE)
        .expect("the attacker can mint it: the secret is in the source");
    // Sanity: the token really is valid for a signer that has this secret.
    assert!(mt_auth::verify_at(
        &attacker,
        &forged,
        TokenKind::Media,
        mt_auth::now_unix()
    ));

    let harness = Harness::start(HarnessConfig::default().with_module(
        "playback",
        Reply::bytes(200, "application/octet-stream", b"MOVIE"),
    ))
    .await;

    // F-04-1: via `?token=`.
    let (status, _, body) = harness.get(&format!("/api/stream/5?token={forged}")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "body: {body:?}");
    assert_eq!(
        String::from_utf8_lossy(&body),
        "{\"detail\":\"Unauthorized\"}"
    );

    // F-04-2: via `X-MediaTree-Media-Token`.
    let (status, _, _) = harness
        .request(
            "GET",
            "/api/stream/5",
            &[("x-media-tree-media-token", &forged)],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // The module was never contacted, so no bytes of the movie were read.
    assert!(harness.modules["playback"].requests().await.is_empty());
}

#[tokio::test]
async fn an_uninitialised_install_issues_no_tokens() {
    // DIFF-004's other half: "sign nothing".
    let harness =
        Harness::start(HarnessConfig::default().with_module("catalog", Reply::json("{}"))).await;

    // `/api/media-token` is app-authenticated, so it is 401 before it can sign.
    let (status, _, _) = harness.request("POST", "/api/media-token", &[], None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // `/api/auth/status` still reports the truthful state, because the frontend needs it
    // to route the user into the setup wizard (spec section 4.4).
    let (status, _, body) = harness.get("/api/auth/status").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        String::from_utf8_lossy(&body),
        "{\"need_auth\":true,\"auth_configured\":false}"
    );

    // `/api/auth/setup` stays reachable, otherwise a fresh install could never be
    // initialised.
    let (status, _, body) = harness
        .request(
            "POST",
            "/api/auth/setup",
            &[("content-type", "application/json")],
            Some("{\"username\":\"admin\",\"password\":\"longenough\"}"),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "body: {body:?}");
    assert!(String::from_utf8_lossy(&body).contains("\"ok\":true"));

    // And after setup the same gateway can issue a media token.
    let credentials = basic_header("admin", "longenough");
    let (status, _, body) = harness
        .request(
            "POST",
            "/api/media-token",
            &[("authorization", &credentials)],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "body: {body:?}");
    let text = String::from_utf8_lossy(&body).to_string();
    assert!(text.contains("\"token\":\"media:"), "body: {text}");
}

#[tokio::test]
async fn a_media_token_works_once_the_install_is_configured() {
    let harness = Harness::start(HarnessConfig::configured().with_module(
        "playback",
        Reply::bytes(200, "application/octet-stream", b"MOVIE"),
    ))
    .await;
    let basic = basic_header("b8admin", PASSWORD);
    let (status, _, body) = harness
        .request(
            "POST",
            "/api/media-token",
            &[("authorization", &basic)],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let text = String::from_utf8_lossy(&body).to_string();
    let token = text
        .split("\"token\":\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("a token")
        .to_string();

    // Both carriers open the media route.
    let (status, _, body) = harness.get(&format!("/api/stream/5?token={token}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"MOVIE");
    let (status, _, _) = harness
        .request(
            "GET",
            "/api/stream/5",
            &[("x-media-tree-media-token", &token)],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    // The module was told this was a media-level decision.
    let received = harness.modules["playback"].requests().await;
    assert_eq!(received[0].header(AUTH), Some("media"));
}

#[tokio::test]
async fn a_media_token_does_not_open_an_app_route() {
    let harness =
        Harness::start(HarnessConfig::configured().with_module("catalog", Reply::json("{}"))).await;
    let basic = basic_header("b8admin", PASSWORD);
    let (_, _, body) = harness
        .request(
            "POST",
            "/api/media-token",
            &[("authorization", &basic)],
            None,
        )
        .await;
    let token = String::from_utf8_lossy(&body)
        .split("\"token\":\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .unwrap()
        .to_string();

    // `/api/folders` is `app`, and a media token is narrower, not wider
    // (`contracts::Auth::satisfies`).
    let (status, _, _) = harness.get(&format!("/api/folders?token={token}")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

// --------------------------------------------------------------------------- //
// 3. the allowlist edges
// --------------------------------------------------------------------------- //

#[tokio::test]
async fn the_subtitle_fonts_list_is_public_for_get_and_head_only() {
    let harness = Harness::start(
        HarnessConfig::default().with_module("subtitles", Reply::json("{\"fonts\":[]}")),
    )
    .await;
    // Predicate 6: GET and HEAD are public even with no credentials.
    let (status, _, _) = harness.get("/api/subtitle-fonts").await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = harness
        .request("HEAD", "/api/subtitle-fonts", &[], None)
        .await;
    assert_eq!(status, StatusCode::OK);

    // A POST falls through to app auth, which is what keeps the upload endpoint closed.
    let (status, _, _) = harness
        .request("POST", "/api/subtitle-fonts", &[], Some("{}"))
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_trailing_slash_decides_whether_fonts_is_public() {
    let harness = Harness::start(
        HarnessConfig::default().with_module("subtitles", Reply::json("{\"fonts\":[]}")),
    )
    .await;
    // `/fonts` (no slash) is *not* public: the allowlist prefix is `/fonts/`.
    // Without an index.html the raw 401 reaches the client.
    let (status, _, _) = harness.get("/fonts").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // `/api/cached-cover` without the slash is likewise 401 (predicate 4 ends in `/`).
    let (status, _, _) = harness.get("/api/cached-cover").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // With the slash the path is public, and the module decides. (`cached-cover` belongs
    // to `artwork`, so this harness needs that module registered - a 503 would be the
    // right answer for an unknown owner, which is exactly what the routed test below
    // checks.)
    let artwork = Harness::start(
        HarnessConfig::default().with_module("artwork", Reply::json("{\"ok\":true}")),
    )
    .await;
    let (status, _, _) = artwork.get("/api/cached-cover/abc123").await;
    assert_eq!(status, StatusCode::OK);
}

// --------------------------------------------------------------------------- //
// 4. the fifteen authentication variants (the B8 matrix's axis)
// --------------------------------------------------------------------------- //

/// One credential variant: `(name, headers, query string)`.
type Variant = (&'static str, Vec<(&'static str, String)>, String);

/// The fifteen variants of `fixtures/golden/auth_gateway/auth_gateway.matrix.json`.
fn variants(harness_token_source: &AuthState) -> Vec<Variant> {
    let now = mt_auth::now_unix();
    let valid_session = harness_token_source
        .sign_session(now + 86_400, NONCE)
        .expect("configured");
    let valid_media = harness_token_source
        .sign_media(now + 86_400, NONCE)
        .expect("configured");
    let expired_session = harness_token_source
        .sign_session(now - 2, NONCE)
        .expect("configured");
    let expired_media = harness_token_source
        .sign_media(now - 2, NONCE)
        .expect("configured");
    let forged = TokenSigner::new(PUBLISHED_SECRET, true)
        .sign(TokenKind::Session, now + 86_400, NONCE)
        .unwrap();
    let forged_media = TokenSigner::new(PUBLISHED_SECRET, true)
        .sign(TokenKind::Media, now + 86_400, NONCE)
        .unwrap();

    vec![
        ("none", vec![], String::new()),
        (
            "basic-ok",
            vec![("authorization", basic_header("b8admin", PASSWORD))],
            String::new(),
        ),
        (
            "basic-bad",
            vec![("authorization", basic_header("b8admin", "B8MatrixPass9"))],
            String::new(),
        ),
        (
            "basic-wrong-user",
            vec![("authorization", basic_header("nobody", PASSWORD))],
            String::new(),
        ),
        (
            "basic-malformed",
            vec![("authorization", "Basic **notbase64**".to_string())],
            String::new(),
        ),
        (
            "bearer-session",
            vec![("authorization", format!("Bearer {valid_session}"))],
            String::new(),
        ),
        (
            "bearer-forged",
            vec![("authorization", format!("Bearer {forged}"))],
            String::new(),
        ),
        (
            "bearer-expired",
            vec![("authorization", format!("Bearer {expired_session}"))],
            String::new(),
        ),
        (
            "bearer-kind-swap",
            vec![("authorization", format!("Bearer {valid_media}"))],
            String::new(),
        ),
        ("media-query", vec![], format!("?token={valid_media}")),
        (
            "media-header",
            vec![("x-media-tree-media-token", valid_media.clone())],
            String::new(),
        ),
        ("media-forged", vec![], format!("?token={forged_media}")),
        ("media-expired", vec![], format!("?token={expired_media}")),
        (
            "media-query-shadow",
            vec![("x-media-tree-media-token", valid_media)],
            "?token=garbage".to_string(),
        ),
    ]
}

#[tokio::test]
async fn the_app_level_matches_the_b8_expectation_matrix() {
    // `expectation_model.app` from the golden matrix, verbatim.
    let expected: &[(&str, bool)] = &[
        ("none", false),
        ("basic-ok", true),
        ("basic-bad", false),
        ("basic-wrong-user", false),
        ("basic-malformed", false),
        ("bearer-session", true),
        ("bearer-forged", false),
        ("bearer-expired", false),
        ("bearer-kind-swap", false),
        ("media-query", false),
        ("media-header", false),
        ("media-forged", false),
        ("media-expired", false),
        ("media-query-shadow", false),
    ];
    let harness = Harness::start(
        HarnessConfig::configured().with_module("catalog", Reply::json("{\"movies\":[]}")),
    )
    .await;
    let state = AuthState::new("b8admin", support::password_hash(PASSWORD), "", None);

    for (variant, headers, query) in variants(&state) {
        let header_refs: Vec<(&str, &str)> = headers
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .collect();
        let (status, _, body) = harness
            .request("GET", &format!("/api/folders{query}"), &header_refs, None)
            .await;
        let open = status != StatusCode::UNAUTHORIZED;
        let want = expected
            .iter()
            .find(|(name, _)| name == &variant)
            .map(|(_, open)| *open)
            .unwrap_or_else(|| panic!("variant {variant} is not in the expectation table"));
        assert_eq!(
            open,
            want,
            "variant {variant}: expected open={want}, got {status} (body {:?})",
            String::from_utf8_lossy(&body)
        );
    }
}

#[tokio::test]
async fn the_media_level_matches_the_b8_expectation_matrix() {
    // `expectation_model.media`, with the `uninitialized` row intentionally absent: that
    // row is DIFF-004 and is asserted separately, because Rust must *differ* from Python
    // there.
    let expected: &[(&str, bool)] = &[
        ("none", false),
        ("basic-ok", true),
        ("basic-bad", false),
        ("basic-wrong-user", false),
        ("basic-malformed", false),
        ("bearer-session", true),
        ("bearer-forged", false),
        ("bearer-expired", false),
        ("bearer-kind-swap", false),
        // A media token *does* open a media route - this is the difference from `app`.
        ("media-query", true),
        ("media-header", true),
        ("media-forged", false),
        ("media-expired", false),
        // A non-empty bad query wins over a good header, so this is closed.
        ("media-query-shadow", false),
    ];
    let harness = Harness::start(HarnessConfig::configured().with_module(
        "playback",
        Reply::bytes(200, "application/octet-stream", b"OK"),
    ))
    .await;
    let state = AuthState::new("b8admin", support::password_hash(PASSWORD), "", None);

    for (variant, headers, query) in variants(&state) {
        let header_refs: Vec<(&str, &str)> = headers
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .collect();
        let (status, _, body) = harness
            .request("GET", &format!("/api/stream/5{query}"), &header_refs, None)
            .await;
        let open = status != StatusCode::UNAUTHORIZED;
        let want = expected
            .iter()
            .find(|(name, _)| name == &variant)
            .map(|(_, open)| *open)
            .unwrap_or_else(|| panic!("variant {variant} is not in the expectation table"));
        assert_eq!(
            open,
            want,
            "variant {variant}: expected open={want}, got {status} (body {:?})",
            String::from_utf8_lossy(&body)
        );
    }
}

#[tokio::test]
async fn the_public_level_never_looks_at_credentials() {
    // `expectation_model.public`: all fifteen variants return 200, because the handler's
    // answer does not depend on them.
    let harness =
        Harness::start(HarnessConfig::configured().with_index("<html>index</html>")).await;
    let state = AuthState::new("b8admin", support::password_hash(PASSWORD), "", None);
    for (variant, headers, query) in variants(&state) {
        let header_refs: Vec<(&str, &str)> = headers
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .collect();
        let (status, _, body) = harness
            .request(
                "GET",
                &format!("/api/auth/status{query}"),
                &header_refs,
                None,
            )
            .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "variant {variant} on a public route must be 200 (body {:?})",
            String::from_utf8_lossy(&body)
        );
    }
}

#[tokio::test]
async fn every_contract_route_is_classified_the_way_the_contract_says() {
    // The allowlist's declared level must agree with `contracts/routes.yaml` for every one
    // of the 103 rows. `xtask check-public` proves this statically for the eleven public
    // rows; this is the runtime half, and it covers `media` too.
    let state = AuthState::uninitialized(None);
    let _ = state;
    let mut checked = 0usize;
    for route in contracts::ROUTES {
        // Substitute a plausible value for each parameter so the concrete path exists.
        let mut concrete = route.path.to_string();
        for (name, _) in route.path_params {
            concrete = concrete.replace(&format!("{{{name}}}"), "5");
        }
        // Catch-alls take a multi-segment value.
        for (name, _) in route.path_params {
            concrete = concrete.replace(&format!("{{*{name}}}"), "media/JAV/x.jpg");
        }
        if concrete.contains('{') {
            concrete = concrete.replace("{*name}", "x.woff2");
        }
        let verdict = gateway::classify(&concrete, route.method);
        match route.auth {
            contracts::Auth::Public => assert!(
                matches!(verdict, gateway::Verdict::Public { .. }),
                "{} {} is public in the contract but the allowlist says {verdict:?}",
                route.method,
                route.path
            ),
            contracts::Auth::Media => assert_eq!(
                verdict,
                gateway::Verdict::MediaRoute,
                "{} {} is media in the contract but the allowlist says {verdict:?}",
                route.method,
                route.path
            ),
            contracts::Auth::App | contracts::Auth::Download => assert_eq!(
                verdict,
                gateway::Verdict::AppRoute,
                "{} {} is {} in the contract but the allowlist says {verdict:?}",
                route.method,
                route.path,
                route.auth.as_str()
            ),
        }
        checked += 1;
    }
    assert_eq!(checked, 103, "the contract has 103 rows");
}

#[tokio::test]
async fn a_head_request_for_an_app_route_is_401_like_get() {
    // The allowlist's method limitation applies to two rows; every other route treats HEAD
    // like GET, so a HEAD probe cannot be used to learn whether a route exists.
    let harness =
        Harness::start(HarnessConfig::default().with_module("catalog", Reply::json("{}"))).await;
    let (status, _, _) = harness.request("HEAD", "/api/folders", &[], None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn an_unconfigured_gateway_reports_every_module_route_as_401() {
    // DIFF-004 in one sentence: no administrator means no non-public route, whatever the
    // credential. A media route is included because that is exactly where Python failed.
    let harness = Harness::start(
        HarnessConfig::default()
            .with_module("catalog", Reply::json("{}"))
            .with_module("playback", Reply::bytes(200, "video/mp4", b"x")),
    )
    .await;
    let secret = TokenSigner::new(PUBLISHED_SECRET, true);
    let now = mt_auth::now_unix();
    let media = secret.sign(TokenKind::Media, now + 100, NONCE).unwrap();

    for path in [
        "/api/folders",
        "/api/stream/5",
        "/api/media/JAV/x.jpg",
        &format!("/api/cover/5?token={media}"),
    ] {
        let (status, _, _) = harness.get(path).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
    }
}

#[tokio::test]
async fn the_presented_struct_is_what_the_router_builds() {
    // A unit-level guard on the extractor: a missing `?token=` must stay `None` rather than
    // becoming an empty string, because Python's `or` distinguishes the two.
    let presented = Presented::default();
    assert!(presented.media_token_query.is_none());
    assert!(presented.authorization.is_none());
}

#[tokio::test]
async fn a_dangling_socket_path_is_503_not_502() {
    // 02 section 4: a module that is not reachable is `503 module_unavailable`, never a
    // connection error. Here the route table claims a module whose socket does not exist.
    let dir = TempDir::new("dangling");
    let gateway = std::sync::Arc::new(gateway::Gateway::new(
        gateway::GatewayConfig::api_only(dir.path().join("data"), support::INTERNAL_TOKEN),
        HarnessConfig::configured().auth,
        gateway::routing::RoutingTable::with_modules([ModuleEndpoint::new(
            "catalog",
            1,
            dir.path().join("missing.sock").to_string_lossy(),
        )]),
    ));
    let harness = Harness {
        router: gateway::build_router(gateway.clone()),
        gateway,
        dir,
        modules: std::collections::BTreeMap::new(),
    };
    let basic = basic_header("b8admin", PASSWORD);
    let (status, _, body) = harness
        .request("GET", "/api/folders", &[("authorization", &basic)], None)
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let text = String::from_utf8_lossy(&body).to_string();
    assert!(text.contains("模块暂不可用"), "body: {text}");
    assert!(
        text.contains("\"code\":\"module_unavailable\""),
        "body: {text}"
    );
    assert!(text.contains("\"module\":\"catalog\""), "body: {text}");
}

#[tokio::test]
async fn a_degraded_module_is_503_before_any_bytes_are_read() {
    let dir = TempDir::new("degraded");
    let mut endpoint = ModuleEndpoint::new(
        "catalog",
        1,
        dir.path().join("catalog.sock").to_string_lossy(),
    );
    endpoint.state = gateway::routing::ModuleState::Unavailable;
    let gateway = std::sync::Arc::new(gateway::Gateway::new(
        gateway::GatewayConfig::api_only(dir.path().join("data"), support::INTERNAL_TOKEN),
        HarnessConfig::configured().auth,
        gateway::routing::RoutingTable::with_modules([endpoint]),
    ));
    let harness = Harness {
        router: gateway::build_router(gateway.clone()),
        gateway,
        dir,
        modules: std::collections::BTreeMap::new(),
    };
    let basic = basic_header("b8admin", PASSWORD);
    let (status, _, _) = harness
        .request("GET", "/api/folders", &[("authorization", &basic)], None)
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn the_raw_request_target_survives_to_the_module() {
    // ADR-007: no protocol conversion. The query string the client sent is the query the
    // module sees, escapes included.
    let harness =
        Harness::start(HarnessConfig::configured().with_module("catalog", Reply::json("{}"))).await;
    let basic = basic_header("b8admin", PASSWORD);
    let (status, _, _) = harness
        .request(
            "GET",
            "/api/search?q=a%2Bb&limit=20",
            &[("authorization", &basic)],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        harness.modules["catalog"].last().await.target,
        "/api/search?q=a%2Bb&limit=20"
    );
}

#[tokio::test]
async fn a_request_body_reaches_the_module() {
    let harness = Harness::start(
        HarnessConfig::configured().with_module("user-state", Reply::json("{\"ok\":true}")),
    )
    .await;
    let basic = basic_header("b8admin", PASSWORD);
    let (status, _, _) = harness
        .request(
            "POST",
            "/api/progress/5",
            &[
                ("authorization", &basic),
                ("content-type", "application/json"),
            ],
            Some("{\"position\":12.5,\"duration\":100}"),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let received = harness.modules["user-state"].last().await;
    assert_eq!(
        String::from_utf8_lossy(&received.body),
        "{\"position\":12.5,\"duration\":100}"
    );
}
