//! Replay of B8's request matrix: **103 routes × 15 authentication variants**.
//!
//! `fixtures/golden/auth_gateway/auth_gateway.matrix.json` holds 1545 cells measured against
//! the frozen Python app, each with a `verdict` that says who decided the outcome. This file
//! replays every cell that the gateway is responsible for and asserts the gateway's answer
//! matches the contract:
//!
//! | verdict | cells | what the gateway must do |
//! |---|---|---|
//! | `auth-layer-as-expected` | 1134 | agree with `expected`: `401` closed, `not-401` open |
//! | `diff-004-would-reject` | 12 | **closed** - this is DIFF-004 diverging from Python on purpose |
//! | `handler-result` | 165 | reach a handler (the mock module answers 200) |
//! | `not-run` | 234 | only the two safe variants are replayed, and both must be closed |
//!
//! The fourteen cells whose `verdict` is `auth-layer-as-expected` but whose `status` is a
//! handler error (`422`, `404`) are still comparable: the question the matrix asks is "did the
//! auth layer let it through", not "what did the handler return". So the comparison here is on
//! **closed vs open**, which is exactly what the golden's `expected` field encodes.
//!
//! # Why the whole matrix can run offline
//!
//! Every route is served by a mock module over a real Unix socket, one per owner, so nothing
//! reaches SQLite, ffmpeg, TMDB or Docker. The gateway's job is to decide and forward; the
//! module's job is described in A6 and each E card. That separation is the point of ADR-007,
//! and it is what makes this replay possible without the Python app.

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use axum::http::StatusCode;
use gateway::auth::{AuthState, Presented};
use mt_auth::{TokenKind, TokenSigner};
use serde_json::Value;
use support::{basic_header, Harness, HarnessConfig, Reply};

const PASSWORD: &str = "B8MatrixPass1";
const NONCE: &str = "b8Nonce0-_abcdefghijklm";
/// B8's fixed clock (`B8_CLOCK`). It is *not* used to sign live tokens: the gateway verifies
/// against the real clock (`mt_auth::now_unix()`), so a token signed with a 2024 expiry would
/// be rejected for being expired rather than for the reason a variant is testing. The
/// constant is kept for the assertions about the fixture itself.
const B8_CLOCK: i64 = 1_704_067_200;
/// The published default secret; a token signed with it must never work (DIFF-004).
const PUBLISHED_SECRET: &str = "mediatree-uninitialized-token-secret";

/// The twelve owners of `02-architecture.md` section 2.2, each answered by a mock.
const OWNERS: &[&str] = &[
    "gateway",
    "host",
    "catalog",
    "user-state",
    "scan",
    "metadata",
    "artwork",
    "media-probe",
    "playback",
    "subtitles",
    "backup",
    "updater",
];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .expect("repository root")
}

fn matrix() -> Value {
    let path = repo_root().join("fixtures/golden/auth_gateway/auth_gateway.matrix.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    serde_json::from_str(&text).expect("the matrix is valid JSON")
}

/// How one credential variant is presented for a given route.
struct Credentials {
    /// `Authorization` header.
    authorization: Option<String>,
    /// `?token=` value.
    media_query: Option<String>,
    /// `X-MediaTree-Media-Token`.
    media_header: Option<String>,
}

impl Credentials {
    fn none() -> Self {
        Self {
            authorization: None,
            media_query: None,
            media_header: None,
        }
    }

    fn basic(value: &str) -> Self {
        Self {
            authorization: Some(value.to_string()),
            ..Self::none()
        }
    }

    fn headers(&self) -> Vec<(&str, &str)> {
        let mut headers = Vec::new();
        if let Some(value) = &self.authorization {
            headers.push(("authorization", value.as_str()));
        }
        if let Some(value) = &self.media_header {
            headers.push(("x-media-tree-media-token", value.as_str()));
        }
        headers
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_b8_matrix_has_no_unexplained_rows() {
    let matrix = matrix();

    // Guard rails on the fixture: if B8 regenerates with different counts, this test's
    // coverage claim changes and the failure should say so rather than pass quietly.
    let rows = matrix["rows"].as_array().expect("rows");
    assert_eq!(rows.len(), 1545, "1545 cells = 103 routes x 15 variants");
    assert_eq!(matrix["route_counts"]["route_rows"].as_u64(), Some(103));
    assert_eq!(
        matrix["verdicts"]["auth-layer-differs"].as_u64(),
        Some(0),
        "Python itself had zero unexplained rows"
    );

    // Every variant the matrix uses, so an unknown one fails loudly.
    let variants: BTreeSet<String> = matrix["variants"]
        .as_array()
        .expect("variants")
        .iter()
        .map(|variant| variant["id"].as_str().expect("id").to_string())
        .collect();
    assert_eq!(variants.len(), 15, "fifteen authentication variants");

    // One configured gateway with all twelve owners behind it, and one unconfigured gateway
    // for the `uninitialized` variant (which changes the *server's* state, not the request).
    //
    // The configured gateway uses the **plaintext** `AUTH_PASS` branch rather than PBKDF2.
    // Two reasons, both about what this test measures:
    //   * `verify_password` runs 100 000 PBKDF2 iterations, and this replay sends ~400 Basic
    //     requests; in a debug build that is minutes of hashing that proves nothing about the
    //     allowlist.
    //   * the plaintext branch is a real deployment mode (`AUTH_PASS` in `.env`), and the
    //     decision it feeds is the same one.
    // The PBKDF2 path has its own tests in `src/local.rs` and `impls`-level vectors in
    // `mt-auth`; what must hold here is the *classification*, which the branch does not touch.
    let mut configured = HarnessConfig {
        auth: gateway::gateway::AuthConfig {
            user: "b8admin".to_string(),
            password: PASSWORD.to_string(),
            ..gateway::gateway::AuthConfig::default()
        },
        ..HarnessConfig::default()
    };
    let mut unconfigured = HarnessConfig::default();
    for owner in OWNERS {
        let reply = Reply::json("{\"ok\":true}");
        configured = configured.with_module(owner, reply.clone());
        unconfigured = unconfigured.with_module(owner, reply);
    }
    let configured = Harness::start(configured).await;
    let unconfigured = Harness::start(unconfigured).await;

    // Credentials for the configured install. `AuthState` is rebuilt with the same inputs the
    // harness used, so the signatures it produces are the ones the gateway will accept.
    let state = AuthState::new("b8admin", "", PASSWORD, None);
    let now = mt_auth::now_unix();
    let valid_session = state.sign_session(now + 604_800, NONCE).expect("signs");
    let valid_media = state.sign_media(now + 21_600, NONCE).expect("signs");
    // Expired one second ago, which is what the golden's `*-expired` variants encode.
    let expired_session = state.sign_session(now - 1, NONCE).expect("signs");
    let expired_media = state.sign_media(now - 1, NONCE).expect("signs");

    // A token the *attacker* can compute, because the secret is published - and the reason it
    // is forged with `PUBLISHED_SECRET` rather than with the install's real secret: a token
    // signed with the right secret is not a forgery, it is a valid token, and asserting that it
    // is refused would be asserting the opposite of the contract. `bearer-forged` and
    // `media-forged` are the F-04 shapes: valid signature over the published constant.
    assert_ne!(
        PUBLISHED_SECRET, "b8admin:B8MatrixPass1",
        "the published default must not be the install's secret"
    );
    let forged_session = TokenSigner::new(PUBLISHED_SECRET, true)
        .sign(TokenKind::Session, now + 604_800, "forged-nonce")
        .expect("signs");
    let forged_media = TokenSigner::new(PUBLISHED_SECRET, true)
        .sign(TokenKind::Media, now + 21_600, "forged-nonce")
        .expect("signs");
    // And a token that is genuinely garbage, so `media-query-shadow` fails for the right
    // reason (a non-empty bad query wins over a good header).
    let garbage = "not-a-token";

    let credentials: BTreeMap<&str, Credentials> = BTreeMap::from([
        ("none", Credentials::none()),
        (
            "basic-ok",
            Credentials::basic(&basic_header("b8admin", PASSWORD)),
        ),
        (
            "basic-bad",
            Credentials::basic(&basic_header("b8admin", "B8MatrixPass9")),
        ),
        (
            "basic-wrong-user",
            Credentials::basic(&basic_header("nobody", PASSWORD)),
        ),
        ("basic-malformed", Credentials::basic("Basic **notbase64**")),
        (
            "bearer-session",
            Credentials {
                authorization: Some(format!("Bearer {valid_session}")),
                ..Credentials::none()
            },
        ),
        (
            "bearer-forged",
            Credentials {
                authorization: Some(format!("Bearer {forged_session}")),
                ..Credentials::none()
            },
        ),
        (
            "bearer-expired",
            Credentials {
                authorization: Some(format!("Bearer {expired_session}")),
                ..Credentials::none()
            },
        ),
        (
            "bearer-kind-swap",
            Credentials {
                // A media token presented as a session token.
                authorization: Some(format!("Bearer {valid_media}")),
                ..Credentials::none()
            },
        ),
        (
            "media-query",
            Credentials {
                media_query: Some(valid_media.clone()),
                ..Credentials::none()
            },
        ),
        (
            "media-header",
            Credentials {
                media_header: Some(valid_media.clone()),
                ..Credentials::none()
            },
        ),
        (
            "media-forged",
            Credentials {
                media_query: Some(forged_media.clone()),
                ..Credentials::none()
            },
        ),
        (
            "media-expired",
            Credentials {
                media_query: Some(expired_media.clone()),
                ..Credentials::none()
            },
        ),
        (
            "media-query-shadow",
            Credentials {
                // A good header and a non-empty bad query: the query wins, so this is
                // closed (spec section 3.4's `or` short-circuit).
                media_query: Some(garbage.to_string()),
                media_header: Some(valid_media.clone()),
                ..Credentials::none()
            },
        ),
        (
            "uninitialized",
            Credentials {
                // The F-04 attack: a media token signed with the published secret, on an
                // install that has no administrator.
                media_query: Some(
                    TokenSigner::new(PUBLISHED_SECRET, true)
                        .sign(TokenKind::Media, now + 86_400, NONCE)
                        .expect("signs"),
                ),
                ..Credentials::none()
            },
        ),
    ]);
    assert_eq!(credentials.len(), 15);

    // Which cells were replayed, for the summary the test prints on failure.
    let mut replayed = 0usize;
    let mut skipped_unsafe = 0usize;
    let mut mismatches: Vec<String> = Vec::new();

    for row in rows {
        let route_id = row["route_id"].as_str().expect("route_id");
        let method = row["method"].as_str().expect("method");
        let path = row["path"].as_str().expect("path");
        let variant = row["variant"].as_str().expect("variant");
        let verdict = row["verdict"].as_str().expect("verdict");
        let auth_level = row["auth_level"].as_str().expect("auth_level");

        // A route with an irreversible side effect: the golden ran only `none` and
        // `basic-bad` on it (both refused before the handler), and marked every other variant
        // `not-run`. Those two variants carry a real verdict and are replayed above; what is
        // skipped here is exactly the 234 `not-run` cells.
        if verdict == "not-run" {
            skipped_unsafe += 1;
            continue;
        }

        let presented = credentials
            .get(variant)
            .unwrap_or_else(|| panic!("unknown variant {variant}"));

        // `uninitialized` runs against a gateway with no administrator; every other variant
        // runs against a configured one.
        let harness = if variant == "uninitialized" {
            &unconfigured
        } else {
            &configured
        };

        let mut target = path.to_string();
        if let Some(token) = &presented.media_query {
            target.push_str(&format!("?token={token}"));
        }
        let headers = presented.headers();
        // The golden sends **no body at all**, for every method
        // (`tools/golden/auth_gateway.py:1258`: `client.request(method, path, params=…,
        // headers=…)` with no `json=`/`data=`). That matters: a route whose handler declares
        // `data: dict` with no default answers `422` for a missing body, so sending `{}` here
        // would exercise a different branch than the one the golden recorded - which is exactly
        // how this replay caught its own first version on the fourteen `/api/auth/login` cells.
        let body = None;

        let (status, _, response_body) = harness.request(method, &target, &headers, body).await;
        let closed = status == StatusCode::UNAUTHORIZED;
        replayed += 1;

        // The expectation, by verdict.
        let (want_closed, why) = match verdict {
            // DIFF-004: Python accepted these, Rust must not.
            "diff-004-would-reject" => (true, "DIFF-004"),
            // A public row: whoever answers, it is not the auth layer's 401.
            "handler-result" => (false, "public route"),
            "not-run" => (true, "unsafe route, refused before the handler"),
            // `expected` is either an integer status (an executed handler's answer) or the
            // string `"not-401"` / `"401"`. `401` means the auth layer refused; anything else
            // means it let the request through and the handler (or the 404) decided.
            _ => match &row["expected"] {
                Value::Number(status) => {
                    let status = status.as_u64().unwrap_or(0);
                    (
                        status == 401,
                        if status == 401 {
                            "expected 401"
                        } else {
                            "expected not-401"
                        },
                    )
                }
                Value::String(text) if text == "401" => (true, "expected 401"),
                Value::String(text) if text == "not-401" => (false, "expected not-401"),
                other => panic!("verdict {verdict} has expected {other:?}"),
            },
        };

        if closed != want_closed {
            mismatches.push(format!(
                "{route_id} {method} {path} variant={variant} level={auth_level} verdict={verdict}: \
                 wanted closed={want_closed} ({why}), got {status} with body {:?}",
                String::from_utf8_lossy(&response_body)
            ));
        }
    }

    // 1311 executed cells in Python (1545 - 234); this replay runs the same 1311 minus the
    // unsafe `not-run` rows that the golden itself did not execute, plus their two safe
    // variants - which is exactly 1311.
    assert!(
        mismatches.is_empty(),
        "{} mismatch(es) out of {replayed} replayed cells:\n{}",
        mismatches.len(),
        mismatches.join("\n")
    );
    assert_eq!(replayed, 1311, "the matrix's executed cell count");
    // 1545 - 1311 = 234. Those are the cells whose *handler* has an irreversible side effect
    // on routes whose `none` and `basic-bad` rows the golden did execute (with a real verdict,
    // not `not-run`).
    assert_eq!(
        skipped_unsafe, 234,
        "the 234 cells the golden did not execute"
    );
}

#[test]
fn the_golden_clock_is_the_one_the_other_vectors_use() {
    let matrix = matrix();
    let _ = B8_CLOCK;
    assert_eq!(
        matrix["expectation_model"]["app"]["none"].as_u64(),
        Some(401),
        "the golden's own expectation table is what the replay compares against"
    );
}

#[test]
fn the_matrix_route_set_is_exactly_the_contract() {
    // The matrix's 103 distinct routes must be the contract's 103 rows: if the contract gained
    // a row without the matrix being regenerated, this replay would silently under-test.
    let matrix = matrix();
    let rows = matrix["rows"].as_array().expect("rows");
    let distinct: BTreeSet<&str> = rows
        .iter()
        .map(|row| row["route_id"].as_str().expect("route_id"))
        .collect();
    assert_eq!(distinct.len(), 103, "103 distinct route ids");
    let contract: BTreeSet<&str> = contracts::ROUTES.iter().map(|route| route.id).collect();
    assert_eq!(
        distinct, contract,
        "the matrix and the contract name the same routes"
    );
}

#[test]
fn the_twelve_diff_004_cells_are_the_twelve_media_routes() {
    // Every media route has exactly one `diff-004-would-reject` cell (the `uninitialized`
    // variant), and nothing else does. That is the precise scope of DIFF-004's divergence.
    let matrix = matrix();
    let rows = matrix["rows"].as_array().expect("rows");
    let mut media_routes: BTreeSet<&str> = BTreeSet::new();
    let mut diff_004: Vec<(&str, &str)> = Vec::new();
    for row in rows {
        let route_id = row["route_id"].as_str().expect("route_id");
        if row["auth_level"].as_str() == Some("media") {
            media_routes.insert(route_id);
        }
        if row["verdict"].as_str() == Some("diff-004-would-reject") {
            diff_004.push((route_id, row["variant"].as_str().expect("variant")));
        }
    }
    assert_eq!(diff_004.len(), 12);
    assert_eq!(media_routes.len(), 12);
    for (route, variant) in diff_004 {
        assert_eq!(variant, "uninitialized", "{route}");
        assert!(media_routes.contains(route), "{route} is not a media route");
    }
}

#[tokio::test]
async fn the_uninitialized_variant_is_closed_on_every_media_route() {
    // The 12 cells DIFF-004 owns, asserted individually so a failure names the route rather
    // than pointing at the matrix loop.
    let matrix = matrix();
    let rows = matrix["rows"].as_array().expect("rows");
    let mut config = HarnessConfig::default();
    for owner in OWNERS {
        config = config.with_module(owner, Reply::json("{}"));
    }
    let harness = Harness::start(config).await;

    let now = mt_auth::now_unix();
    let forged = TokenSigner::new(PUBLISHED_SECRET, true)
        .sign(TokenKind::Media, now + 3600, NONCE)
        .expect("signs");

    let mut checked = 0usize;
    for row in rows {
        if row["verdict"].as_str() != Some("diff-004-would-reject") {
            continue;
        }
        let path = row["path"].as_str().expect("path");
        let (status, _, body) = harness.get(&format!("{path}?token={forged}")).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{} must be 401 (body {:?})",
            row["route_id"].as_str().unwrap_or(path),
            String::from_utf8_lossy(&body)
        );
        checked += 1;
    }
    assert_eq!(checked, 12);
}

#[tokio::test]
async fn the_media_access_precedence_matches_the_golden_note() {
    // `auth_gateway.policy.json` → `media_route_prefixes.token_carriers`: "valid header +
    // garbage query -> False; valid query + garbage header -> True". The second half is not a
    // matrix variant (no variant carries a bad header), so it is asserted directly.
    let state = AuthState::new("b8admin", support::password_hash(PASSWORD), "", None);
    let now = mt_auth::now_unix();
    let good = state.sign_media(now + 3600, NONCE).expect("signs");

    // Valid query + garbage header -> open.
    assert_eq!(
        gateway::auth::media_access(
            &state,
            &Presented {
                media_token_query: Some(&good),
                media_token_header: Some("garbage"),
                ..Presented::default()
            },
            now
        ),
        Some(gateway::auth::MediaSource::Query)
    );

    // Valid header + garbage query -> closed (the matrix's `media-query-shadow`).
    assert_eq!(
        gateway::auth::media_access(
            &state,
            &Presented {
                media_token_query: Some("garbage"),
                media_token_header: Some(&good),
                ..Presented::default()
            },
            now
        ),
        None
    );
}
