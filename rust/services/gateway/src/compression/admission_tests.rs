//! One controlled codec slot, a local clock and ordinary response frames.

use super::{io, source, BodyExt, Bytes, Duration, FutureExt, GzipSlots, Response, StatusCode};
use crate::compression::stream_response;
use crate::timeouts::LOCAL_MS;

fn asset() -> (tokio::sync::mpsc::Sender<io::Result<Bytes>>, Response) {
    let (sender, body) = source();
    sender.try_send(Ok(Bytes::from(vec![b'x'; 256]))).unwrap();
    (sender, Response::new(body))
}

async fn assert_unavailable(response: Response) {
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(!response.headers().contains_key("content-encoding"));
    assert!(response
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_static_waiter_expires_at_the_local_budget_and_drops_its_source() {
    let pools = GzipSlots::new(1);
    let pool = pools.for_path("/assets/title.css");
    let busy = pool.acquire().await.unwrap();
    let (sender, response) = asset();
    let mut waiting = Box::pin(stream_response(response, Some(256), pool, false));
    assert!(waiting.as_mut().now_or_never().is_none());
    tokio::time::advance(Duration::from_millis(LOCAL_MS - 1)).await;
    assert!(waiting.as_mut().now_or_never().is_none());
    tokio::time::advance(Duration::from_millis(1)).await;
    let response = waiting.now_or_never().expect("local budget ends the wait");
    assert_unavailable(response).await;
    assert!(sender.is_closed());

    let mut next = Box::pin(pool.acquire());
    assert!(
        next.as_mut().now_or_never().is_none(),
        "expiration released the waiting place"
    );
    drop(busy);
    assert!(next.await.is_some());
}

#[tokio::test(start_paused = true)]
async fn an_expired_waiter_cannot_take_a_codec_returned_at_the_deadline() {
    let pools = GzipSlots::new(1);
    let pool = pools.for_path("/assets/title.css");
    let busy = pool.acquire().await.unwrap();
    let mut waiting = Box::pin(pool.acquire());
    assert!(waiting.as_mut().now_or_never().is_none());
    tokio::time::advance(Duration::from_millis(LOCAL_MS)).await;
    drop(busy);
    assert!(waiting.await.is_none());
    assert_eq!(pool.available_permits(), 1);
}

#[tokio::test(start_paused = true)]
async fn each_one_slot_pool_allows_only_one_waiter_and_cancel_restores_its_place() {
    let pools = GzipSlots::new(1);
    for path in ["/assets/title.css", "/api/folders"] {
        let pool = pools.for_path(path);
        let busy = pool.acquire().await.unwrap();
        let mut waiting = Box::pin(pool.acquire());
        assert!(waiting.as_mut().now_or_never().is_none());
        let (sender, response) = asset();
        let refused = stream_response(response, Some(256), pool, false)
            .now_or_never()
            .expect("a full wait list returns immediately");
        assert_unavailable(refused).await;
        assert!(sender.is_closed());

        drop(waiting);
        let (sender, response) = asset();
        let mut next = Box::pin(stream_response(response, Some(256), pool, false));
        assert!(next.as_mut().now_or_never().is_none());
        drop(busy);
        let admitted = next.await;
        assert_eq!(admitted.headers()["content-encoding"], "gzip");
        assert_eq!(pool.available_permits(), 0);
        drop(admitted);
        assert!(sender.is_closed());
        assert_eq!(pool.available_permits(), 1);
    }
}
