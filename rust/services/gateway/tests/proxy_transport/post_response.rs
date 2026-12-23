//! Complete final responses release downstream immediately. The request direction
//! stays tied to its original body, the module connection, and any route deadline.
use super::*;

async fn acknowledged(limit: Option<Duration>) -> (mpsc::Sender<Bytes>, UnixStream) {
    let peer = Peer::new();
    let (tx, upload) = upload_source();
    let result = peer.forward("POST", Some(2), upload, limit);
    let mut module = peer.request_head().await;
    tx.send(Bytes::from_static(b"a")).await.unwrap();
    assert_eq!(module.read_u8().await.unwrap(), b'a');
    module
        .write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
        .await
        .unwrap();
    let (head, response) = guarded("early acknowledgment", result)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(head.status, 204);
    assert!(to_bytes(response.into_body(), 0).await.unwrap().is_empty());
    (tx, module)
}

#[tokio::test]
async fn original_deadline_releases_post_response_input_and_uds() {
    let (tx, mut module) = acknowledged(ordinary()).await;
    advance(121).await;
    guarded("expired input released", tx.closed()).await;
    assert_eq!(
        guarded("module sees actual upload close", module.read(&mut [0]))
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn completed_module_close_releases_post_response_input_without_a_deadline() {
    let (tx, module) = acknowledged(None).await;
    drop(module);
    guarded("completed module releases input", tx.closed()).await;
}

#[tokio::test]
async fn actual_incomplete_input_ends_the_post_response_upload() {
    let (tx, mut module) = acknowledged(None).await;
    drop(tx);
    assert_eq!(
        guarded("module sees cancelled input", module.read(&mut [0]))
            .await
            .unwrap(),
        0
    );
}
