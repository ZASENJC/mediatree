use super::*;
use std::io::ErrorKind;
use tokio::io::duplex;
use tokio::time::{sleep, timeout};

const TICK: Duration = Duration::from_secs(1);

fn client() -> InternalClient {
    // Pure memory transport in these tests. The path is used for configuration only.
    InternalClient::from_path("/run/example/1.sock", "test").unwrap()
}

fn assert_timeout(result: Result<CallResponse, IpcError>) {
    assert!(
        matches!(result, Err(IpcError::Io(ref e)) if e.kind() == ErrorKind::TimedOut),
        "{result:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn connect_and_blocked_write_expire_on_the_same_clock() {
    let client = client();
    let end = Instant::now() + TICK * 4;
    let (stream, mut peer) = duplex(1);
    let connect = async {
        sleep(TICK * 3).await;
        Ok(stream)
    };
    assert_timeout(
        client
            .send_until(end, "POST", "/", Some(b"x"), connect)
            .await,
    );
    assert_eq!(Instant::now(), end);
    let mut bytes = Vec::new();
    peer.read_to_end(&mut bytes).await.unwrap();
    assert_eq!(bytes, b"P");
}

#[tokio::test(start_paused = true)]
async fn progress_on_each_phase_does_not_renew_the_deadline() {
    let client = client();
    let end = Instant::now() + TICK * 5;
    let (stream, mut peer) = duplex(512);
    let neighbor = tokio::spawn(async move {
        sleep(TICK * 2).await;
        let mut request = [0; 160];
        assert!(peer.read(&mut request).await.unwrap() > 0);
        peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\na")
            .await
            .unwrap();
        sleep(TICK * 2).await;
        peer.write_all(b"b").await.unwrap();
        sleep(TICK * 2).await;
        assert!(peer.write_all(b"c").await.is_err());
    });
    let connect = async {
        sleep(TICK).await;
        Ok(stream)
    };
    assert_timeout(client.send_until(end, "GET", "/", None, connect).await);
    assert_eq!(Instant::now(), end);
    neighbor.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn dropping_a_pending_call_cancels_connect_or_read() {
    let client = client();
    for connecting in [true, false] {
        let (stream, mut peer) = duplex(512);
        let connect = async move {
            if connecting {
                sleep(TICK * 10).await;
            }
            Ok(stream)
        };
        let call = client.send_until(Instant::now() + TICK * 20, "GET", "/", None, connect);
        assert!(timeout(TICK, call).await.is_err());
        // EOF proves the operation's socket was dropped. No detached worker remains.
        let mut bytes = Vec::new();
        peer.read_to_end(&mut bytes).await.unwrap();
        assert_eq!(bytes.is_empty(), connecting);
    }
}

#[tokio::test(start_paused = true)]
async fn a_connection_ready_at_the_deadline_never_starts_a_write() {
    let client = client();
    let (stream, mut peer) = duplex(512);
    let end = Instant::now() + TICK;
    let connect = async {
        tokio::time::sleep_until(end).await;
        Ok(stream)
    };
    assert_timeout(
        client
            .send_until(end, "POST", "/", Some(b"x"), connect)
            .await,
    );
    let mut bytes = Vec::new();
    peer.read_to_end(&mut bytes).await.unwrap();
    assert!(bytes.is_empty());
}

#[tokio::test(start_paused = true)]
async fn connect_ready_between_the_precise_deadline_and_timer_tick_writes_nothing() {
    let client = client();
    let (stream, mut peer) = duplex(512);
    let end = Instant::now() + Duration::from_micros(100);
    let connect = async {
        tokio::time::advance(Duration::from_micros(200)).await;
        Ok(stream)
    };
    assert_timeout(
        client
            .send_until(end, "POST", "/", Some(b"x"), connect)
            .await,
    );
    let mut bytes = Vec::new();
    peer.read_to_end(&mut bytes).await.unwrap();
    assert!(bytes.is_empty(), "expired call wrote {} bytes", bytes.len());
}

#[tokio::test(start_paused = true)]
async fn connection_itself_is_timed() {
    let client = client();
    let end = Instant::now() + TICK;
    let connect = std::future::pending::<Result<tokio::io::DuplexStream, IpcError>>();
    assert_timeout(client.send_until(end, "GET", "/", None, connect).await);
    assert_eq!(Instant::now(), end);
}
