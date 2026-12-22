//! Replay of B8's measured F-04 tokens against the gateway's own auth decision.
//!
//! `tests/auth_flow.rs` builds its forged tokens with `mt-auth`, which proves the *gate* works
//! but not that the token Python's golden recorded is the token the gate sees. This file
//! closes that gap: it reads `fixtures/golden/auth_gateway/auth_gateway.tokens.json` and feeds
//! each recorded `f04_forgery` token to [`gateway::auth::AppCredentials`] with
//! `auth_configured == false`, asserting the answer is "refused" in every case.
//!
//! The distinction matters because the golden token is a **fixed string** with a fixed clock
//! and a fixed nonce (`attacker-chosen-nonce`), so this is a byte-level replay rather than a
//! restatement of the implementation. A regression that re-enables the published-secret
//! fallback fails here even if someone also "fixes" `mt-auth`.

use std::path::PathBuf;

use gateway::auth::{presented_media_token, AuthState};
use serde_json::Value;

const CLOCK: i64 = 1_704_067_200;

fn golden() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../fixtures/golden/auth_gateway/auth_gateway.tokens.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    serde_json::from_str(&text).expect("the golden token file is valid JSON")
}

#[test]
fn every_recorded_f04_forgery_is_refused_by_an_unconfigured_install() {
    let golden = golden();
    let scenarios = golden["f04_forgery"]["scenarios"]
        .as_array()
        .expect("scenarios");
    assert_eq!(scenarios.len(), 5, "B8 recorded five F-04 scenarios");

    let state = AuthState::uninitialized();
    assert!(!state.configured());
    for scenario in scenarios {
        let id = scenario["id"].as_str().expect("id");
        let token = scenario["token"].as_str().expect("token");
        for (query, header) in [(Some(token), None), (None, Some(token))] {
            let token = presented_media_token(query, header);
            assert!(!state.verify_media(token, CLOCK), "{id}");
        }
        assert!(!state.verify_session(token, CLOCK), "{id}");
    }
}

#[test]
fn the_recorded_f04_tokens_really_are_valid_under_the_published_secret() {
    // The control: these tokens are not garbage. With the secret an attacker knows and a
    // signer that is allowed to verify, all five verify - which is precisely why Python's
    // missing `auth_configured` check was exploitable, and why "refused" above means the
    // gate worked rather than the signature being broken.
    let golden = golden();
    for scenario in golden["f04_forgery"]["scenarios"]
        .as_array()
        .expect("scenarios")
    {
        let id = scenario["id"].as_str().expect("id");
        let secret = scenario["secret"].as_str().expect("secret");
        let token = scenario["token"].as_str().expect("token");
        // F-04-5 carries no `kind` field (it is the session-branch row); the token's own
        // prefix is the authoritative statement of which family it belongs to, so it is read
        // from there rather than defaulted.
        let kind = scenario
            .get("kind")
            .and_then(|value| value.as_str())
            .unwrap_or_else(|| token.split(':').next().unwrap_or("media"));
        let expected_kind = if kind == "auth" {
            mt_auth::TokenKind::Session
        } else {
            mt_auth::TokenKind::Media
        };
        let attacker = mt_auth::TokenSigner::new(secret, true);
        assert!(
            mt_auth::verify_at(&attacker, token, expected_kind, CLOCK),
            "{id}: the recorded token must verify under the recorded secret, otherwise the \
             scenario does not demonstrate the vulnerability"
        );
    }
}

#[test]
fn the_golden_clock_and_nonce_are_the_ones_the_vectors_assume() {
    // Guard rails on the fixture itself: if B8 regenerates with a different clock, the
    // assertions above would silently test a different second.
    let golden = golden();
    assert_eq!(golden["clock"].as_i64(), Some(CLOCK));
    assert_eq!(golden["nonce"].as_str(), Some("b8Nonce0-_abcdefghijklm"));
    assert_eq!(golden["secret"].as_str(), Some("b8admin:b8hash"));
}

#[test]
fn the_gateway_reproduces_the_goldens_own_session_and_media_vectors() {
    // The twenty-one sign/verify vectors B8 measured, replayed through the crate the gateway
    // actually calls, with the fixed clock. This is the "zero difference on the token axis"
    // claim, in the crate that consumes it.
    let golden = golden();
    let secret = golden["secret"].as_str().expect("secret").to_string();
    let cases = golden["cases"].as_array().expect("cases");
    assert_eq!(cases.len(), 21, "B8 recorded 21 vectors");

    for case in cases {
        let id = case["id"].as_str().expect("id");
        let token = case["token"].as_str().expect("token");
        let now = case["now"].as_i64().expect("now");
        let secret = case["secret"].as_str().unwrap_or(&secret);
        let expected = case["expected"].as_bool().expect("expected");
        let kind = match case["kind"].as_str().expect("kind") {
            "auth" => mt_auth::TokenKind::Session,
            "media" => mt_auth::TokenKind::Media,
            other => panic!("unknown kind {other}"),
        };
        let signer = mt_auth::TokenSigner::new(secret, true);
        let actual = mt_auth::verify_at(&signer, token, kind, now);
        assert_eq!(actual, expected, "vector {id}: {token}");
        // The same answer through the gateway's own wrapper, so the wrapper's guard cannot
        // diverge from the primitive on a configured install.
        let state = AuthState::new("b8admin", "b8hash", "");
        let wrapped = match kind {
            mt_auth::TokenKind::Session => state.verify_session(token, now),
            _ => state.verify_media(token, now),
        };
        // `AuthState::new("b8admin", "b8hash", ..)` builds the secret `b8admin:b8hash`, so the
        // wrapper agrees with the primitive for every vector that uses the golden secret.
        if secret == "b8admin:b8hash" {
            assert_eq!(wrapped, expected, "wrapped vector {id}");
        }
    }
}
