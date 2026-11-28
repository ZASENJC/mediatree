//! Check negotiated representation headers after axum finishes routing HEAD.

mod support;

use axum::http::StatusCode;
use support::{Harness, HarnessConfig};

#[tokio::test]
async fn gzip_head_and_get_report_the_same_representation_and_length() {
    let harness = Harness::start(HarnessConfig::default().with_index("test")).await;
    harness.dir.write("dist/assets/credits.json", &[b' '; 512]);
    let request_headers = [("accept-encoding", "gzip")];
    let (status, get, body) = harness
        .request("GET", "/assets/credits.json", &request_headers, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(get["content-encoding"], "gzip");
    assert!(!get.contains_key("content-length"));
    assert!(!body.is_empty());
    let (status, head, body) = harness
        .request("HEAD", "/assets/credits.json", &request_headers, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.is_empty());
    for header in ["content-encoding", "content-length", "vary"] {
        assert_eq!(head.get(header), get.get(header), "{header}");
    }
}
