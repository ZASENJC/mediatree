//! Replay of the B8 golden token vectors (task card C7).
//!
//! The source of truth is `fixtures/golden/auth_gateway/auth_gateway.tokens.json`,
//! read at test time rather than copied into Rust source. That is deliberate: if
//! B8 regenerates the golden (for example after a Python drift fix), a copied
//! vector would keep passing while the real contract had moved. Reading the file
//! turns a stale expectation into a compile-passing, test-failing commit.
//!
//! Path resolution: `CARGO_MANIFEST_DIR` is `rust/crates/mt-auth`, and the
//! repository root is three levels up.

use std::path::PathBuf;

use mt_auth::{verify_at, TokenKind, TokenSigner};
use serde_json::Value;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("..")
        .canonicalize()
        .expect("repository root is reachable from the crate directory")
}

fn golden_tokens() -> Value {
    let path = repo_root().join("fixtures/golden/auth_gateway/auth_gateway.tokens.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    serde_json::from_str(&text).expect("golden token fixture is valid JSON")
}

fn kind_of(label: &str) -> TokenKind {
    match label {
        "auth" => TokenKind::Session,
        "media" => TokenKind::Media,
        // The golden file has no download vectors yet (DIFF-003 defines the
        // format, Python never shipped it). Fail loudly rather than silently
        // defaulting, so a regenerated golden that adds them is noticed.
        other => panic!("unknown token kind {other:?} in the golden fixture"),
    }
}

#[test]
fn every_golden_token_case_verifies_as_recorded() {
    let golden = golden_tokens();
    let clock = golden["clock"].as_i64().expect("clock is an integer");
    let cases = golden["cases"].as_array().expect("cases is an array");
    assert!(
        cases.len() >= 21,
        "the B8 fixture carries 21 cases; found {} - the file was truncated?",
        cases.len()
    );

    let mut checked = 0;
    for case in cases {
        let id = case["id"].as_str().expect("case id");
        let secret = case["secret"].as_str().expect("case secret");
        let token = case["token"].as_str().expect("case token");
        let expected = case["expected"].as_bool().expect("case expected");
        let kind = kind_of(case["kind"].as_str().expect("case kind"));

        // `secret` and `now` are per-case in the fixture: the F-04 scenarios use
        // a different secret, and future cases may use a different clock.
        let now = case["now"].as_i64().unwrap_or(clock);
        let signer = TokenSigner::new(secret, true);

        assert_eq!(
            verify_at(&signer, token, kind, now),
            expected,
            "golden case {id:?} (token {token:?}) should verify as {expected}"
        );
        checked += 1;
    }
    assert_eq!(checked, cases.len());
}

#[test]
fn golden_case_ids_are_the_documented_traps() {
    // Pin the specific rows the task card calls out, so deleting one of them from
    // the fixture cannot silently weaken the suite above.
    let golden = golden_tokens();
    let ids: Vec<&str> = golden["cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|case| case["id"].as_str().unwrap())
        .collect();
    for required in [
        "session.valid",
        "session.rejected-as-media",
        "media.valid",
        "media.rejected-as-session",
        "media.expiry-equal-now",
        "media.expiry-one-second-past",
        "media.expiry-far-future",
        "media.sig-uppercase-hex",
        "media.sig-truncated",
        "media.sig-flipped-bit",
        "media.three-parts",
        "media.five-parts",
        "media.nonce-empty",
        "media.nonce-with-colon",
        "media.expiry-plus-sign",
        "media.expiry-underscore",
        "media.expiry-float",
        "media.expiry-fullwidth-digit",
        "media.empty",
        "media.garbage",
        "media.none-like",
    ] {
        assert!(
            ids.contains(&required),
            "golden case {required:?} is missing"
        );
    }
}

#[test]
fn f04_forgery_tokens_are_rejected_once_uninitialised_is_refused() {
    // DIFF-004: the Python baseline ACCEPTS these (`python_accepts: true`); Rust
    // must refuse them because `auth_configured` is false. This is the only
    // intentional divergence in this crate, and it is a security fix.
    let golden = golden_tokens();
    let scenarios = golden["f04_forgery"]["scenarios"]
        .as_array()
        .expect("f04 scenarios");
    assert!(!scenarios.is_empty());

    for scenario in scenarios {
        let id = scenario["id"].as_str().expect("scenario id");
        let secret = scenario["secret"].as_str().expect("scenario secret");
        let token = scenario["token"].as_str().expect("scenario token");
        // Five of the six scenarios omit `kind`, so the token's own prefix is the
        // only field that is always present. F-04-5 is an `auth:` token, which is
        // the row proving the *session* path was already gated by
        // `auth_configured`; only the media path was open.
        let kind = kind_of(token.split(':').next().expect("token has a prefix"));

        let now = 1_704_067_200;
        // Uninitialised: refusal.
        let uninitialised = TokenSigner::new(secret, false);
        assert!(
            !verify_at(&uninitialised, token, kind, now),
            "scenario {id:?} must be refused while auth_configured is false (DIFF-004)"
        );

        // Sanity: with the same secret and `configured = true` the forgery *does*
        // verify, which is precisely why the gate matters. If this ever stops
        // being true the fixture changed its meaning, not the code. (`F-04-5` is
        // also true here: Python's middleware rejected it because the session path
        // checked `auth_configured`, not because its signature was wrong.)
        let configured = TokenSigner::new(secret, true);
        assert!(
            verify_at(&configured, token, kind, now),
            "scenario {id:?} is expected to be accepted with the same secret once configured; \
             the fixture's `python_accepts` records that"
        );
    }
}

#[test]
fn issuing_a_token_reproduces_the_golden_string() {
    // The sign direction, not just verification: a Rust-issued session token must
    // be byte-identical to what `/api/auth/login` returns.
    let golden = golden_tokens();
    let signer = TokenSigner::new(golden["secret"].as_str().expect("golden secret"), true);
    let nonce = golden["nonce"].as_str().expect("golden nonce");
    let session_expiry = golden["session_expiry"].as_i64().expect("session expiry");
    let media_expiry = golden["media_expiry"].as_i64().expect("media expiry");

    assert_eq!(
        signer
            .sign(TokenKind::Session, session_expiry, nonce)
            .as_deref(),
        Some(golden["session_token"].as_str().unwrap())
    );
    assert_eq!(
        signer
            .sign(TokenKind::Media, media_expiry, nonce)
            .as_deref(),
        Some(golden["media_token"].as_str().unwrap())
    );
}
