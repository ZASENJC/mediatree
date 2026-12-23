//! Password checks compared with Python 1.1.02. An administrator who upgrades from it signs
//! in with a hash of one of these kinds.

use mt_auth::{hash_password, verify_password};
use serde_json::Value;

/// The recording names its hashes instead of printing them. They come from
/// `tools/golden/auth_gateway.py`, computed by Python.
fn stored(label: &str) -> &'static str {
    match label {
        "pbkdf2 correct" | "pbkdf2 wrong" | "empty password" => {
            "pbkdf2:b8b8b8b8b8b8b8b8b8b8b8b8b8b8b8b8:\
             d412f0d61bcdaf0eac99dc3d050b879f69c8b175ba5ab2c798007ff40485b19c"
        }
        "legacy sha256 correct -> upgrade" | "legacy sha256 wrong" => {
            "5f5ed10fd0b1d8c2d425c0739cebefd7114191f8791b7b0aec77b9205a89501b"
        }
        "empty stored hash" => "",
        "pbkdf2 with 2 parts" => "pbkdf2:aa",
        "pbkdf2 with empty key hex" => "pbkdf2:b8b8b8b8b8b8b8b8b8b8b8b8b8b8b8b8:",
        "pbkdf2 with non-hex salt" => {
            "pbkdf2:zz:0000000000000000000000000000000000000000000000000000000000000000"
        }
        other => panic!("the recording has a new case: {other}"),
    }
}

fn golden() -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../fixtures/golden/auth_gateway/auth_gateway.passwords.json");
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[test]
fn every_recorded_password_check_has_the_same_result() {
    let golden = golden();
    let cases = golden["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 9);
    for case in cases {
        let label = case["label"].as_str().unwrap();
        let password = case["password"].as_str().unwrap();
        let check = verify_password(password, stored(label));
        assert_eq!(case["valid"], check.valid, "{label}");
        assert_eq!(case["upgraded"], check.upgraded.is_some(), "{label}");
        let upgraded = check.upgraded.unwrap_or_default();
        let prefix: String = upgraded.chars().take(7).collect();
        assert_eq!(case["upgraded_hash_prefix"], prefix, "{label}");
        if !upgraded.is_empty() {
            let again = verify_password(password, &upgraded);
            assert!(again.valid && again.upgraded.is_none(), "{label}");
        }
    }
}

/// Python has to be able to read a new hash after a rollback.
#[test]
fn a_new_hash_has_the_recorded_layout() {
    let format = &golden()["format"];
    let hash = hash_password("B8MatrixPass1");
    let parts: Vec<_> = hash.split(':').collect();
    assert_eq!(format["split_parts"], parts.len());
    assert_eq!(parts[0], "pbkdf2");
    assert_eq!(format["salt_bytes"], parts[1].len() / 2);
    assert_eq!(format["key_bytes"], parts[2].len() / 2);
    assert_eq!(format["iterations"], mt_auth::PBKDF2_ITERATIONS);
}
