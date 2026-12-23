//! The order of the layers, compared with what Python 1.1.02 answered: the login page
//! outside, then CORS, then the credentials.
mod support;

use serde_json::Value;
use support::{Harness, HarnessConfig, Reply};

#[tokio::test]
async fn every_recorded_effect_of_the_layer_order_is_the_same() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../fixtures/golden/auth_gateway/auth_gateway.middleware.json");
    let golden: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let config = HarnessConfig::configured()
        .with_index("<html></html>")
        .with_module("catalog", Reply::json("{}"));
    let harness = Harness::start(config).await;
    let origin = ("origin", "https://b8.invalid");
    let preflight = [origin, ("access-control-request-method", "GET")];
    let effects = golden["measured_effects"].as_array().unwrap();
    assert_eq!(effects.len(), 5);
    for effect in effects {
        let case = effect["case"].as_str().unwrap();
        let mut words = case.split(' ');
        let (method, path) = (words.next().unwrap(), words.next().unwrap());
        let headers: &[_] = match method {
            "OPTIONS" => &preflight,
            _ if case.contains("Origin") => &[origin],
            _ => &[],
        };
        let (status, answered, body) = harness.request(method, path, headers, None).await;
        let header = |name: &str| {
            answered
                .get(name)
                .map_or(Value::Null, |v| v.as_str().into())
        };
        let body = String::from_utf8(body).unwrap();
        for (key, expected) in effect.as_object().unwrap() {
            let actual = match key.as_str() {
                "measured_status" => status.as_u16().into(),
                "measured_body" => body.as_str().into(),
                "measured_content_type" => header("content-type"),
                "measured_header" => header("access-control-allow-origin"),
                other => {
                    assert!(!other.starts_with("measured"), "{case}: {other}");
                    continue;
                }
            };
            assert_eq!(&actual, expected, "{case}: {key}");
        }
    }
}
